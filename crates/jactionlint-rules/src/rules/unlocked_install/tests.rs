//! The tests of rule_unlocked_install_cooldown_test.go, rule_unlocked_install_scripts_test.go, and the tests of
//! unlocked-install in profile_test.go and rule_batch_d_test.go. Each case is a repository in a temporary directory
//! with the files of the case, as `baselineProject` makes it.

use std::ops::Add;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::pass::Visitor;

/// A workflow being built from parts, so that the cases read like the Go ones (`run("a") + run("b")`).
#[derive(Clone)]
struct Src(String);

impl Add<Src> for Src {
    type Output = Src;
    fn add(self, o: Src) -> Src {
        Src(self.0 + &o.0)
    }
}

impl Add<Src> for &str {
    type Output = Src;
    fn add(self, o: Src) -> Src {
        Src(self.to_string() + &o.0)
    }
}

impl From<&str> for Src {
    fn from(s: &str) -> Src {
        Src(s.to_string())
    }
}

fn src(s: impl Into<Src>) -> Src {
    s.into()
}

fn wf(head: &str, step: impl Into<Src>) -> Src {
    Src(format!(
        "name: CI\non: push\npermissions: {{}}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\n{head}jobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    steps:\n{}",
        step.into().0
    ))
}

fn run(c: &str) -> Src {
    Src(format!("      - run: {c}\n"))
}

fn block(lines: &[&str]) -> Src {
    Src(format!("      - run: |\n          {}\n", lines.join("\n          ")))
}

const PEDANTIC: &str = "profile: default\nrules:\n  unlocked-install:\n    pedantic: true\n";
const DEFAULT: &str = "profile: default\n";

/// A new empty directory for a repository.
fn temp_repo() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "jactionlint-unlocked-install-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(path: &std::path::Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// The messages of unlocked-install for the workflow, with the configuration, in a repository with the files (or
/// in no repository when `files` is `None`).
fn lint(workflow: &str, config: &str, files: Option<&[(&str, &str)]>) -> Vec<String> {
    lint_errs(workflow, config, files).iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect()
}

/// The findings of unlocked-install for the workflow, as [`lint`].
fn lint_errs(workflow: &str, config: &str, files: Option<&[(&str, &str)]>) -> Vec<jactionlint_core::Error> {
    let root = files.map(|files| {
        let d = temp_repo();
        for (name, content) in files {
            write(&d.join(name), content);
        }
        d
    });
    let (w, errs) = jactionlint_workflow::parse(workflow);
    assert!(errs.is_empty(), "{errs:?}");
    let cfg = jactionlint_config::parse_config(config.as_bytes()).unwrap();
    let mut r = RuleUnlockedInstall::new(Some(workflow.as_bytes()), root.as_ref().map_or("", |d| d.to_str().unwrap()));
    r.base.set_config(Arc::new(cfg));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    if let Some(d) = root {
        let _ = std::fs::remove_dir_all(d);
    }
    r.base.take_errs()
}

fn count(msgs: &[String], what: &str) -> usize {
    msgs.iter().map(|m| m.matches(what).count()).sum()
}

type Case = (&'static str, Src, &'static [(&'static str, &'static str)], usize);

fn check_cases(cases: Vec<Case>, what: &str) {
    let mut failed = Vec::new();
    for (name, w, files, want) in cases {
        let msgs = lint(&w.0, PEDANTIC, Some(files));
        let got = count(&msgs, what);
        if got != want {
            failed.push(format!("{name}: want {want} findings, got {got}: {msgs:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestUnlockedInstallReleaseAge`: the pedantic finding about the release age of the packages that an install
/// resolves.
#[test]
fn release_age() {
    let cases: Vec<Case> = vec![
        // what is reported
        ("pip install", src(wf("", run("pip install requests"))), &[], 1),
        ("pip install of a pinned package", src(wf("", run("pip install requests==2.32.3"))), &[], 1),
        ("python -m pip", src(wf("", run("python -m pip install -r requirements.txt"))), &[], 1),
        ("pip install of the project", src(wf("", run("pip install -e ."))), &[], 1),
        ("uv pip install", src(wf("", run("uv pip install ruff"))), &[], 1),
        ("uv tool install", src(wf("", run("uv tool install ruff"))), &[], 1),
        ("uv add", src(wf("", run("uv add requests"))), &[], 1),
        ("uvx", src(wf("", run("uvx ruff check"))), &[], 1),
        ("pipx run", src(wf("", run("pipx run black ."))), &[], 1),
        ("npm install of a package", src(wf("", run("npm install left-pad"))), &[], 1),
        ("npm global install", src(wf("", run("npm install -g pnpm@9.0.0"))), &[], 1),
        ("npm install without a lock file", src(wf("", run("npm install"))), &[("package.json", "{}")], 1),
        ("yarn add", src(wf("", run("yarn add left-pad"))), &[], 1),
        ("yarn 1", src(wf("", run("yarn install"))), &[("package.json", r#"{"packageManager": "yarn@1.22.22"}"#)], 1),
        ("pnpm add", src(wf("", run("pnpm add left-pad"))), &[], 1),
        ("pnpm install without a lock file", src(wf("", run("pnpm install"))), &[], 1),
        ("bun add", src(wf("", run("bun add left-pad"))), &[], 1),
        // installs that resolve nothing
        ("npm ci", src(wf("", run("npm ci"))), &[], 0),
        ("npm install with the lock file", src(wf("", run("npm install"))), &[("package-lock.json", "{}")], 0),
        ("yarn with the lock file", src(wf("", run("yarn install"))), &[("yarn.lock", "")], 0),
        ("pnpm with the lock file", src(wf("", run("pnpm install"))), &[("pnpm-lock.yaml", "")], 0),
        ("frozen lock file", src(wf("", run("pnpm install --frozen-lockfile"))), &[], 0),
        ("yarn immutable", src(wf("", run("yarn install --immutable"))), &[], 0),
        ("uv sync", src(wf("", run("uv sync"))), &[], 0),
        ("pip with hashes", src(wf("", run("pip install --require-hashes -r requirements.txt"))), &[], 0),
        ("pip with constraints", src(wf("", run("pip install -r requirements.txt -c constraints.txt"))), &[], 0),
        ("npx", src(wf("", run("npx prettier --check ."))), &[], 0),
        ("cargo", src(wf("", run("cargo install cargo-edit"))), &[], 0),
        ("npm run", src(wf("", run("npm run build"))), &[], 0),
        // the command line
        ("uv --exclude-newer", src(wf("", run(r#"uv pip install --exclude-newer "7 days" ruff"#))), &[], 0),
        ("uv --exclude-newer=", src(wf("", run("uv pip install --exclude-newer=2026-01-01 ruff"))), &[], 0),
        ("uvx --exclude-newer", src(wf("", run("uvx --exclude-newer 2026-01-01 ruff"))), &[], 0),
        ("pip --uploaded-prior-to", src(wf("", run("pip install --uploaded-prior-to P7D requests"))), &[], 0),
        ("pipx --pip-args", src(wf("", run(r#"pipx install --pip-args="--uploaded-prior-to P7D" black"#))), &[], 0),
        ("npm --min-release-age", src(wf("", run("npm install --min-release-age=7 left-pad"))), &[], 0),
        ("npm --before", src(wf("", run("npm install --before=2026-01-01 left-pad"))), &[], 0),
        // the workflow
        ("UV_EXCLUDE_NEWER", src(wf("env:\n  UV_EXCLUDE_NEWER: 7 days\n", run("uv pip install ruff"))), &[], 0),
        ("PIP_UPLOADED_PRIOR_TO", src(wf("env:\n  PIP_UPLOADED_PRIOR_TO: P7D\n", run("pip install requests"))), &[], 0),
        (
            "npm_config_min_release_age",
            src(wf("env:\n  npm_config_min_release_age: 7\n", run("npm install left-pad"))),
            &[],
            0,
        ),
        (
            "NPM_CONFIG_MIN_RELEASE_AGE",
            src(wf("env:\n  NPM_CONFIG_MIN_RELEASE_AGE: 7\n", run("npm install left-pad"))),
            &[],
            0,
        ),
        (
            "env of the step",
            src(wf("", "      - run: npm install left-pad\n        env:\n          npm_config_before: 2026-01-01\n")),
            &[],
            0,
        ),
        (
            "npm config set before",
            src(wf("", run("npm config set min-release-age 7") + run("npm install left-pad"))),
            &[],
            0,
        ),
        (
            "a later npm config set",
            src(wf("", run("npm install left-pad") + run("npm config set min-release-age 7"))),
            &[],
            1,
        ),
        ("yarn env", src(wf("env:\n  YARN_NPM_MINIMAL_AGE_GATE: 3d\n", run("yarn add left-pad"))), &[], 0),
        (
            "a later setting in the same script",
            src(wf("", block(&["npm install left-pad", "npm config set min-release-age 7"]))),
            &[],
            1,
        ),
        (
            "an earlier setting in the same script",
            src(wf("", block(&["npm config set min-release-age 7", "npm install left-pad"]))),
            &[],
            0,
        ),
        // the environment variable of another tool does nothing
        (
            "UV_EXCLUDE_NEWER for npm",
            src(wf("env:\n  UV_EXCLUDE_NEWER: 7 days\n", run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "PIP_UPLOADED_PRIOR_TO for yarn",
            src(wf("env:\n  PIP_UPLOADED_PRIOR_TO: P7D\n", run("yarn add left-pad"))),
            &[],
            1,
        ),
        (
            "npm_config_min_release_age for uv",
            src(wf("env:\n  npm_config_min_release_age: 7\n", run("uv pip install ruff"))),
            &[],
            1,
        ),
        (
            "YARN_NPM_MINIMAL_AGE_GATE for pip",
            src(wf("env:\n  YARN_NPM_MINIMAL_AGE_GATE: 3d\n", run("pip install requests"))),
            &[],
            1,
        ),
        ("UV_EXCLUDE_NEWER for uvx", src(wf("env:\n  UV_EXCLUDE_NEWER: 7 days\n", run("uvx ruff check"))), &[], 0),
        (
            "PIP_UPLOADED_PRIOR_TO for pipx",
            src(wf("env:\n  PIP_UPLOADED_PRIOR_TO: P7D\n", run("pipx install black"))),
            &[],
            0,
        ),
        (
            "npm_config_before for pnpm",
            src(wf("env:\n  npm_config_before: 2026-01-01\n", run("pnpm add left-pad"))),
            &[],
            1,
        ),
        ("pnpm env", src(wf("env:\n  pnpm_config_minimum_release_age: 1440\n", run("pnpm add left-pad"))), &[], 0),
        // a script that mentions an option of another tool or a command that is not an install
        ("git log --before", src(wf("", run("git log --before=2.weeks.ago") + run("pip install requests"))), &[], 1),
        (
            "git log --before in the same script",
            src(wf("", block(&["git log --before=1.week.ago", "npm install left-pad"]))),
            &[],
            1,
        ),
        (
            "a script of another tool",
            src(wf("", run("echo uv pip install --exclude-newer 7d") + run("npm install left-pad"))),
            &[],
            1,
        ),
        // a value that switches it off is no cooldown
        ("min age 0", src(wf("env:\n  npm_config_min_release_age: 0\n", run("npm install left-pad"))), &[], 1),
        ("yarn gate 0", src(wf("env:\n  YARN_NPM_MINIMAL_AGE_GATE: 0\n", run("yarn add left-pad"))), &[], 1),
        ("yarn gate 0m", src(wf("env:\n  YARN_NPM_MINIMAL_AGE_GATE: 0m\n", run("yarn add left-pad"))), &[], 1),
        ("uv false", src(wf("env:\n  UV_EXCLUDE_NEWER: 'false'\n", run("uv pip install ruff"))), &[], 1),
        ("empty", src(wf("env:\n  PIP_UPLOADED_PRIOR_TO: ''\n", run("pip install requests"))), &[], 1),
        (
            "an expression",
            src(wf("env:\n  npm_config_min_release_age: ${{ vars.AGE }}\n", run("npm install left-pad"))),
            &[],
            0,
        ),
        (
            "the nearest scope decides: off",
            src(wf(
                "env:\n  npm_config_min_release_age: 7\n",
                "      - run: npm install left-pad\n        env:\n          npm_config_min_release_age: 0\n",
            )),
            &[],
            1,
        ),
        (
            "the nearest scope decides: on",
            src(wf(
                "env:\n  npm_config_min_release_age: 0\n",
                "      - run: npm install left-pad\n        env:\n          npm_config_min_release_age: 7\n",
            )),
            &[],
            0,
        ),
        // the last assignment wins, inside a script, across steps and among the options
        (
            "script: on then off",
            src(wf(
                "",
                block(&[
                    "npm config set min-release-age 7",
                    "npm config set min-release-age 0",
                    "npm install left-pad",
                ]),
            )),
            &[],
            1,
        ),
        (
            "script: off then on",
            src(wf(
                "",
                block(&[
                    "npm config set min-release-age 0",
                    "npm config set min-release-age 7",
                    "npm install left-pad",
                ]),
            )),
            &[],
            0,
        ),
        (
            "steps: on then off",
            src(wf(
                "",
                run("npm config set min-release-age 7")
                    + run("npm config set min-release-age 0")
                    + run("npm install left-pad"),
            )),
            &[],
            1,
        ),
        (
            "steps: off then on",
            src(wf(
                "",
                run("npm config set min-release-age 0")
                    + run("npm config set min-release-age 7")
                    + run("npm install left-pad"),
            )),
            &[],
            0,
        ),
        (
            "steps: on, then off in the step",
            src(wf(
                "",
                run("npm config set min-release-age 7")
                    + block(&["npm config set min-release-age 0", "npm install left-pad"]),
            )),
            &[],
            1,
        ),
        (
            "options: on then off",
            src(wf("", run("npm install --min-release-age=7 --min-release-age=0 left-pad"))),
            &[],
            1,
        ),
        (
            "options: off then on",
            src(wf("", run("npm install --min-release-age=0 --min-release-age=7 left-pad"))),
            &[],
            0,
        ),
        (
            "uv options: on then off",
            src(wf("", run("uv pip install --exclude-newer 7d --exclude-newer false ruff"))),
            &[],
            1,
        ),
        (
            "yarn script: on then off",
            src(wf(
                "",
                run("yarn config set npmMinimalAgeGate 3d")
                    + run("yarn config set npmMinimalAgeGate 0")
                    + run("yarn add left-pad"),
            )),
            &[],
            1,
        ),
        (
            "pip script: off then on",
            src(wf("", run("export PIP_UPLOADED_PRIOR_TO=0") + run("pip install --uploaded-prior-to P7D requests"))),
            &[],
            0,
        ),
        (
            ".npmrc: the last line wins",
            src(wf("", run("npm install left-pad"))),
            &[(".npmrc", "min-release-age=7\nmin-release-age=0\n")],
            1,
        ),
        (
            "pnpm-workspace.yaml: the last line wins",
            src(wf("", run("pnpm add left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAge: 1440\nminimumReleaseAge: 0\n")],
            1,
        ),
        (
            "bunfig: the last line wins",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[install]\nminimumReleaseAge = 100\nminimumReleaseAge = 0\n")],
            1,
        ),
        (
            "pyproject: the last line wins",
            src(wf("", run("uv add ruff"))),
            &[("pyproject.toml", "[tool.uv]\nexclude-newer = \"P7D\"\nexclude-newer = \"false\"\n")],
            1,
        ),
        // npm lets before win over min-release-age inside one place
        (
            "npm: before wins over a zero age",
            src(wf("", run("npm install --min-release-age=0 --before=2026-01-01 left-pad"))),
            &[],
            0,
        ),
        ("npm: both off", src(wf("", run("npm install --min-release-age=0 --before= left-pad"))), &[], 1),
        (
            "npm: before cleared later",
            src(wf("", run("npm install --min-release-age=7 --before=2026-01-01 --before= left-pad"))),
            &[],
            0,
        ),
        (
            "npm: both cleared later",
            src(wf(
                "",
                run("npm install --min-release-age=7 --before=2026-01-01 --min-release-age=0 --before= left-pad"),
            )),
            &[],
            1,
        ),
        // the order of the places: file < workflow env < job env < step env < earlier script < options
        (
            "file on, workflow env off",
            src(wf("env:\n  npm_config_min_release_age: 0\n", run("npm install left-pad"))),
            &[(".npmrc", "min-release-age=7\n")],
            1,
        ),
        (
            "file off, workflow env on",
            src(wf("env:\n  npm_config_min_release_age: 7\n", run("npm install left-pad"))),
            &[(".npmrc", "min-release-age=0\n")],
            0,
        ),
        (
            "job env off over workflow env on",
            src(
                "name: CI\non: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\nenv:\n  npm_config_min_release_age: 7\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    env:\n      npm_config_min_release_age: 0\n    steps:\n"
                    + run("npm install left-pad"),
            ),
            &[],
            1,
        ),
        (
            "step env on over job env off",
            src(
                "name: CI\non: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    env:\n      npm_config_min_release_age: 0\n    steps:\n      - run: npm install left-pad\n        env:\n          npm_config_min_release_age: 7\n",
            ),
            &[],
            0,
        ),
        (
            "env on, script off",
            src(wf(
                "env:\n  npm_config_min_release_age: 7\n",
                run("npm config set min-release-age 0") + run("npm install left-pad"),
            )),
            &[],
            1,
        ),
        // an alias is a step of its own, though it has the position of its anchor
        (
            "env on, script off, then an alias of an earlier install",
            src(wf(
                "env:\n  npm_config_min_release_age: 7\n",
                "      - &install {run: npm install left-pad}\n"
                    + run("npm config set min-release-age 0")
                    + src("      - *install\n"),
            )),
            &[],
            1,
        ),
        (
            "env off, script on",
            src(wf(
                "env:\n  npm_config_min_release_age: 0\n",
                run("npm config set min-release-age 7") + run("npm install left-pad"),
            )),
            &[],
            0,
        ),
        (
            "script off, option on",
            src(wf("", run("npm config set min-release-age 0") + run("npm install --min-release-age=7 left-pad"))),
            &[],
            0,
        ),
        (
            "script on, option off",
            src(wf("", run("npm config set min-release-age 7") + run("npm install --min-release-age=0 left-pad"))),
            &[],
            1,
        ),
        (
            "env on, option off",
            src(wf("env:\n  npm_config_min_release_age: 7\n", run("npm install --min-release-age=0 left-pad"))),
            &[],
            1,
        ),
        (
            "file on, option off",
            src(wf("", run("npm install --min-release-age=0 left-pad"))),
            &[(".npmrc", "min-release-age=7\n")],
            1,
        ),
        (
            "file on, script off, option nothing",
            src(wf("", run("npm config set min-release-age 0") + run("npm install left-pad"))),
            &[(".npmrc", "min-release-age=7\n")],
            1,
        ),
        // .npmrc minimum-release-age is read by pnpm 10.16 up to 11 only
        (
            "pnpm 11 and .npmrc 0 keep the default",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#), (".npmrc", "minimum-release-age=0\n")],
            0,
        ),
        (
            "pnpm 10.16 and .npmrc 0",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@10.16.0"}"#), (".npmrc", "minimum-release-age=0\n")],
            1,
        ),
        (
            "pnpm 10.16 and .npmrc 1440",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@10.16.0"}"#), (".npmrc", "minimum-release-age=1440\n")],
            0,
        ),
        (
            "pnpm 10.15 does not know the setting",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@10.15.0"}"#), (".npmrc", "minimum-release-age=1440\n")],
            1,
        ),
        (
            "pnpm 11 from the job and .npmrc 0",
            src(wf(
                "",
                "      - uses: pnpm/action-setup@v4\n        with:\n          version: 11\n" + run("pnpm add left-pad"),
            )),
            &[(".npmrc", "minimum-release-age=0\n")],
            0,
        ),
        (
            "pnpm 10 from the job and .npmrc 0",
            src(wf(
                "",
                "      - uses: pnpm/action-setup@v4\n        with:\n          version: 10\n" + run("pnpm add left-pad"),
            )),
            &[(".npmrc", "minimum-release-age=0\n")],
            1,
        ),
        (
            "pnpm of an unknown version and .npmrc 0",
            src(wf("", run("pnpm add left-pad"))),
            &[(".npmrc", "minimum-release-age=0\n")],
            1,
        ),
        (
            "pnpm 11 and .npmrc 1440",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#), (".npmrc", "minimum-release-age=1440\n")],
            0,
        ),
        (
            "pnpm 11, .npmrc 0 and the workspace file 0",
            src(wf("", run("pnpm add left-pad"))),
            &[
                ("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#),
                (".npmrc", "minimum-release-age=1440\n"),
                ("pnpm-workspace.yaml", "minimumReleaseAge: 0\n"),
            ],
            1,
        ),
        (
            "pnpm 11 default, env off",
            src(wf("env:\n  pnpm_config_minimum_release_age: 0\n", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#)],
            1,
        ),
        (
            "pnpm 11 default, file off",
            src(wf("", run("pnpm add left-pad"))),
            &[
                ("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#),
                ("pnpm-workspace.yaml", "minimumReleaseAge: 0\n"),
            ],
            1,
        ),
        (
            "pnpm 11 default, option off",
            src(wf("", run("pnpm add --config.minimumReleaseAge=0 left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#)],
            1,
        ),
        (
            "yarn 4.15 default, file off",
            src(wf("", run("yarn add left-pad"))),
            &[("package.json", r#"{"packageManager": "yarn@4.15.0"}"#), (".yarnrc.yml", "npmMinimalAgeGate: 0\n")],
            1,
        ),
        (
            "yarn of an unknown version, file off",
            src(wf("", run("yarn add left-pad"))),
            &[(".yarnrc.yml", "npmMinimalAgeGate: 0m\n")],
            1,
        ),
        (
            "uv.toml wins over pyproject",
            src(wf("", run("uv add ruff"))),
            &[("pyproject.toml", "[tool.uv]\nexclude-newer = \"P7D\"\n"), ("uv.toml", "exclude-newer = false\n")],
            1,
        ),
        // zero durations in every spelling are no cooldown
        ("--exclude-newer 0 days", src(wf("", run(r#"uv pip install --exclude-newer "0 days" ruff"#))), &[], 1),
        ("--exclude-newer P0D", src(wf("", run("uv pip install --exclude-newer P0D ruff"))), &[], 1),
        ("--exclude-newer PT0S", src(wf("", run("uv pip install --exclude-newer=PT0S ruff"))), &[], 1),
        ("--exclude-newer 0h", src(wf("", run("uv pip install --exclude-newer 0h ruff"))), &[], 1),
        ("--exclude-newer 7 days", src(wf("", run(r#"uv pip install --exclude-newer "7 days" ruff"#))), &[], 0),
        ("--exclude-newer P7D", src(wf("", run("uv pip install --exclude-newer P7D ruff"))), &[], 0),
        ("--uploaded-prior-to P0D", src(wf("", run("pip install --uploaded-prior-to P0D requests"))), &[], 1),
        (
            "--uploaded-prior-to 0 days",
            src(wf("", run(r#"pip install --uploaded-prior-to "0 days" requests"#))),
            &[],
            1,
        ),
        ("--uploaded-prior-to P3D", src(wf("", run("pip install --uploaded-prior-to P3D requests"))), &[], 0),
        ("UV_EXCLUDE_NEWER P0D", src(wf("env:\n  UV_EXCLUDE_NEWER: P0D\n", run("uv pip install ruff"))), &[], 1),
        ("uv.toml 0 days", src(wf("", run("uv pip install ruff"))), &[("uv.toml", "exclude-newer = \"0 days\"\n")], 1),
        (
            "pyproject P0D",
            src(wf("", run("uv add ruff"))),
            &[("pyproject.toml", "[tool.uv]\nexclude-newer = \"P0D\"\n")],
            1,
        ),
        ("script PT0S", src(wf("", run("export UV_EXCLUDE_NEWER=PT0S") + run("uv pip install ruff"))), &[], 1),
        // an install that is told not to freeze the lock file resolves
        (
            "pnpm --frozen-lockfile=false",
            src(wf("", run("pnpm install --frozen-lockfile=false"))),
            &[("pnpm-lock.yaml", "")],
            1,
        ),
        (
            "pnpm --no-frozen-lockfile",
            src(wf("", run("pnpm install --no-frozen-lockfile"))),
            &[("pnpm-lock.yaml", "")],
            1,
        ),
        (
            "pnpm --frozen-lockfile=true",
            src(wf("", run("pnpm install --frozen-lockfile=true"))),
            &[("pnpm-lock.yaml", "")],
            0,
        ),
        ("yarn add --frozen-lockfile=false", src(wf("", run("yarn add left-pad --frozen-lockfile=false"))), &[], 1),
        ("yarn --immutable=false", src(wf("", run("yarn install --immutable=false"))), &[("yarn.lock", "")], 1),
        // the files of the repository
        ("uv.toml", src(wf("", run("uv pip install ruff"))), &[("uv.toml", "exclude-newer = \"7 days\"\n")], 0),
        (
            "uv.toml [pip]",
            src(wf("", run("uv pip install ruff"))),
            &[("uv.toml", "[pip]\nexclude-newer = \"2026-01-01T00:00:00Z\"\n")],
            0,
        ),
        ("uv.toml false", src(wf("", run("uv pip install ruff"))), &[("uv.toml", "exclude-newer = false\n")], 1),
        (
            "pyproject [tool.uv]",
            src(wf("", run("uv add ruff"))),
            &[("pyproject.toml", "[project]\nname = \"x\"\n\n[tool.uv]\nexclude-newer = \"P7D\" # a week\n")],
            0,
        ),
        (
            "pyproject [tool.uv.pip]",
            src(wf("", run("uv pip install ruff"))),
            &[("pyproject.toml", "[tool.uv.pip]\nexclude-newer = \"P7D\"\n")],
            0,
        ),
        (
            "pyproject another table",
            src(wf("", run("uv add ruff"))),
            &[("pyproject.toml", "[tool.other]\nexclude-newer = \"P7D\"\n")],
            1,
        ),
        (
            "pyproject does not help pip",
            src(wf("", run("pip install ruff"))),
            &[("pyproject.toml", "[tool.uv]\nexclude-newer = \"P7D\"\n")],
            1,
        ),
        (
            "uv.toml of the working directory",
            src(wf("", "      - run: uv pip install ruff\n        working-directory: py\n")),
            &[("py/uv.toml", "exclude-newer = \"7 days\"\n")],
            0,
        ),
        (
            "uv.toml of another directory",
            src(wf("", "      - run: uv pip install ruff\n        working-directory: py\n")),
            &[("other/uv.toml", "exclude-newer = \"7 days\"\n")],
            1,
        ),
        (
            "uv --project",
            src(wf("", run("uv pip install --project py ruff"))),
            &[("py/uv.toml", "exclude-newer = \"7 days\"\n")],
            0,
        ),
        ("after a cd", src(wf("", run("cd py && uv pip install ruff"))), &[], 0),
        (".npmrc min-release-age", src(wf("", run("npm install left-pad"))), &[(".npmrc", "min-release-age=7\n")], 0),
        (".npmrc min-release-age 0", src(wf("", run("npm install left-pad"))), &[(".npmrc", "min-release-age=0\n")], 1),
        (".npmrc before", src(wf("", run("npm install left-pad"))), &[(".npmrc", "before=2026-01-01\n")], 0),
        (
            ".npmrc does not give bun an age",
            src(wf("", run("bun add left-pad"))),
            &[(".npmrc", "min-release-age=7\n")],
            1,
        ),
        (
            "pnpm-workspace.yaml",
            src(wf("", run("pnpm add left-pad"))),
            &[("pnpm-workspace.yaml", "packages:\n  - a\nminimumReleaseAge: 1440\n")],
            0,
        ),
        (
            "pnpm-workspace.yaml 0",
            src(wf("", run("pnpm add left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "pnpm 11 waits a day by default",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#)],
            0,
        ),
        (
            "pnpm 10",
            src(wf("", run("pnpm add left-pad"))),
            &[("package.json", r#"{"packageManager": "pnpm@10.16.0"}"#)],
            1,
        ),
        (
            "pnpm 11 from the action",
            src(wf(
                "",
                "      - uses: pnpm/action-setup@v4\n        with:\n          version: 11\n      - run: pnpm add left-pad\n",
            )),
            &[],
            0,
        ),
        (
            "pnpm 11 earlier in the same script",
            src(wf("", block(&["corepack prepare pnpm@11.0.0 --activate", "pnpm add left-pad"]))),
            &[],
            0,
        ),
        (
            "pnpm 11 later in the same script",
            src(wf("", block(&["pnpm add left-pad", "corepack prepare pnpm@11.0.0 --activate"]))),
            &[],
            1,
        ),
        // the value of an option or of a setting in a script counts: zero, false and none switch the age off
        ("--min-release-age=0", src(wf("", run("npm install --min-release-age=0 left-pad"))), &[], 1),
        ("--min-release-age 0", src(wf("", run("npm install --min-release-age 0 left-pad"))), &[], 1),
        ("--exclude-newer false", src(wf("", run("uv pip install --exclude-newer false ruff"))), &[], 1),
        ("--exclude-newer=false", src(wf("", run("uv pip install --exclude-newer=false ruff"))), &[], 1),
        (
            "--exclude-newer-package only",
            src(wf("", run("uv pip install --exclude-newer-package foo=2026-01-01 ruff"))),
            &[],
            1,
        ),
        ("--exclude-newer a variable", src(wf("", run("uv pip install --exclude-newer \"$AGE\" ruff"))), &[], 0),
        ("--uploaded-prior-to 0", src(wf("", run("pip install --uploaded-prior-to 0 requests"))), &[], 1),
        ("--before empty", src(wf("", run("npm install --before= left-pad"))), &[], 1),
        (
            "pnpm --config.minimumReleaseAge=0",
            src(wf("", run("pnpm add --config.minimumReleaseAge=0 left-pad"))),
            &[],
            1,
        ),
        (
            "pnpm --config.minimumReleaseAge=1440",
            src(wf("", run("pnpm add --config.minimumReleaseAge=1440 left-pad"))),
            &[],
            0,
        ),
        (
            "pnpm --config.minimumReleaseAgeExclude",
            src(wf("", run("pnpm add --config.minimumReleaseAgeExclude=left-pad left-pad"))),
            &[],
            1,
        ),
        ("bun --minimum-release-age", src(wf("", run("bun add --minimum-release-age 259200 left-pad"))), &[], 0),
        ("bun --minimum-release-age 0", src(wf("", run("bun add --minimum-release-age 0 left-pad"))), &[], 1),
        (
            "npm config set min-release-age 0",
            src(wf("", run("npm config set min-release-age 0") + run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "npm config set min-release-age=0",
            src(wf("", run("npm config set min-release-age=0") + run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "npmrc min-release-age 0 by echo",
            src(wf("", run(r#"echo "min-release-age=0" >> .npmrc"#) + run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "npm config set before empty",
            src(wf("", run("npm config set before ''") + run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "yarn config set gate 0",
            src(wf("", run("yarn config set npmMinimalAgeGate 0") + run("yarn add left-pad"))),
            &[],
            1,
        ),
        (
            "yarn config set gate",
            src(wf("", run("yarn config set npmMinimalAgeGate 3d") + run("yarn add left-pad"))),
            &[],
            0,
        ),
        ("pipx --pip-args off", src(wf("", run(r#"pipx install --pip-args="--uploaded-prior-to 0" black"#))), &[], 1),
        // the files of another tool: .npmrc keys of npm are not read by pnpm and bun
        ("pnpm and the .npmrc of npm", src(wf("", run("pnpm add left-pad"))), &[(".npmrc", "min-release-age=7\n")], 1),
        ("pnpm and before in .npmrc", src(wf("", run("pnpm add left-pad"))), &[(".npmrc", "before=2026-01-01\n")], 1),
        (
            "pnpm and minimum-release-age in .npmrc",
            src(wf("", run("pnpm add left-pad"))),
            &[(".npmrc", "minimum-release-age=1440\n")],
            0,
        ),
        (
            "npm and minimum-release-age in .npmrc",
            src(wf("", run("npm install left-pad"))),
            &[(".npmrc", "minimum-release-age=1440\n")],
            1,
        ),
        (
            "npm min-release-age 0 in .npmrc",
            src(wf("", run("npm install left-pad"))),
            &[(".npmrc", "min-release-age=0\n")],
            1,
        ),
        ("bun and before in .npmrc", src(wf("", run("bun add left-pad"))), &[(".npmrc", "before=2026-01-01\n")], 1),
        // pnpm settings that are not the age
        (
            "pnpm minimumReleaseAgeExclude only",
            src(wf("", run("pnpm add left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAgeExclude:\n  - left-pad\n")],
            1,
        ),
        (
            "pnpm minimumReleaseAgeStrict only",
            src(wf("", run("pnpm add left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAgeStrict: true\n")],
            1,
        ),
        (
            "pnpm exclude in a script",
            src(wf("", run("pnpm config set minimumReleaseAgeExclude left-pad") + run("pnpm add left-pad"))),
            &[],
            1,
        ),
        (
            "pnpm exclude in the environment",
            src(wf("env:\n  pnpm_config_minimum_release_age_exclude: left-pad\n", run("pnpm add left-pad"))),
            &[],
            1,
        ),
        (
            "pnpm age in a script",
            src(wf("", run("pnpm config set minimumReleaseAge 1440") + run("pnpm add left-pad"))),
            &[],
            0,
        ),
        // uv --no-config reads no file
        (
            "uv --no-config with uv.toml",
            src(wf("", run("uv pip install --no-config ruff"))),
            &[("uv.toml", "exclude-newer = \"7 days\"\n")],
            1,
        ),
        (
            "uv --no-config with the option",
            src(wf("", run("uv pip install --no-config --exclude-newer 7d ruff"))),
            &[],
            0,
        ),
        ("uv --config-file", src(wf("", run("uv pip install --config-file other.toml ruff"))), &[], 0),
        ("uv --directory", src(wf("", run("uv add --directory py ruff"))), &[], 0),
        // bunfig.toml: only [install]
        (
            "bunfig another table",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[test]\nminimumReleaseAge = 259200\n")],
            1,
        ),
        (
            "bunfig a subtable of install",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[install.cache]\nminimumReleaseAge = 259200\n")],
            1,
        ),
        (
            "bunfig zero",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[install]\nminimumReleaseAge = 0\n")],
            1,
        ),
        (
            "bunfig excludes only",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[install]\nminimumReleaseAgeExcludes = [\"typescript\"]\n")],
            1,
        ),
        (
            "bunfig after another table",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[test]\nx = 1\n\n[install]\nminimumReleaseAge = 259200\n")],
            0,
        ),
        (
            "pnpm 11 from a script",
            src(wf("", run("corepack prepare pnpm@11.0.0 --activate") + run("pnpm add left-pad"))),
            &[],
            0,
        ),
        (
            "bunfig",
            src(wf("", run("bun add left-pad"))),
            &[("bunfig.toml", "[install]\nminimumReleaseAge = 259200\n")],
            0,
        ),
        ("yarnrc gate", src(wf("", run("yarn add left-pad"))), &[(".yarnrc.yml", "npmMinimalAgeGate: 3d\n")], 0),
        (
            "yarnrc gate numeric",
            src(wf("", run("yarn add left-pad"))),
            &[(".yarnrc.yml", "npmMinimalAgeGate: 1440\n")],
            0,
        ),
        (
            "yarnrc gate 0",
            src(wf("", run("yarn add left-pad"))),
            &[(".yarnrc.yml", "npmMinimalAgeGate: 0\n"), ("package.json", r#"{"packageManager": "yarn@4.15.0"}"#)],
            1,
        ),
        ("yarnrc gate 0m", src(wf("", run("yarn add left-pad"))), &[(".yarnrc.yml", "npmMinimalAgeGate: \"0m\"\n")], 1),
        (
            "yarn 4.15 waits a day by default",
            src(wf("", run("yarn add left-pad"))),
            &[("package.json", r#"{"packageManager": "yarn@4.15.0"}"#)],
            0,
        ),
        (
            "yarn 4.9",
            src(wf("", run("yarn add left-pad"))),
            &[("package.json", r#"{"packageManager": "yarn@4.9.0"}"#), (".yarnrc.yml", "nodeLinker: node-modules\n")],
            1,
        ),
        (
            "yarn 2+ of an unknown version",
            src(wf("", run("yarn add left-pad"))),
            &[(".yarnrc.yml", "nodeLinker: node-modules\n")],
            0,
        ),
        (
            "the setting of another tool",
            src(wf("", run("npm install left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAge: 1440\n")],
            1,
        ),
        // aube waits a day for a release by default, so only a setting that turns that off is reported
        ("aube add", src(wf("", run("aube add left-pad"))), &[], 0),
        ("aube install without a lock file", src(wf("", run("aube install"))), &[], 0),
        ("aube add of a version", src(wf("", run("aube add left-pad@1.3.0"))), &[], 0),
        ("aube ci", src(wf("", run("aube ci"))), &[("aube-workspace.yaml", "minimumReleaseAge: 0\n")], 0),
        ("aube run", src(wf("", run("aube run build"))), &[("aube-workspace.yaml", "minimumReleaseAge: 0\n")], 0),
        (
            "aube frozen",
            src(wf("", run("aube install --frozen-lockfile"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube with the lock file, frozen by CI",
            src(wf("", run("aube install"))),
            &[("aube-lock.yaml", ""), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube with the lock file of pnpm, frozen by CI",
            src(wf("", run("aube install"))),
            &[("pnpm-lock.yaml", ""), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube not frozen, the age off",
            src(wf("", run("aube install --no-frozen-lockfile"))),
            &[("aube-lock.yaml", ""), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube fixing the lock file, the age off",
            src(wf("", run("aube install --fix-lockfile"))),
            &[("aube-lock.yaml", ""), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube preferring the lock file, the age off",
            src(wf("", run("aube install --prefer-frozen-lockfile"))),
            &[("aube-lock.yaml", ""), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube not frozen, the default age",
            src(wf("", run("aube install --no-frozen-lockfile"))),
            &[("aube-lock.yaml", "")],
            0,
        ),
        (
            "aube aube-workspace.yaml 0",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "packages:\n  - a\nminimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube aube-workspace.yaml 1440",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 1440\n")],
            0,
        ),
        (
            "aube pnpm-workspace.yaml 0",
            src(wf("", run("aube add left-pad"))),
            &[("pnpm-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube the aube file wins over the pnpm file (on)",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 1440\n"), ("pnpm-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube the aube file wins over the pnpm file (off)",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 0\n"), ("pnpm-workspace.yaml", "minimumReleaseAge: 1440\n")],
            1,
        ),
        (
            "aube the aube file without the age hides the pnpm file",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "nodeLinker: hoisted\n"), ("pnpm-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube minimumReleaseAgeExclude is not the age",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAgeExclude:\n  - left-pad\n")],
            0,
        ),
        (
            "aube minimumReleaseAgeStrict is not the age",
            src(wf("", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAgeStrict: false\n")],
            0,
        ),
        (
            "aube .npmrc minimumReleaseAge 0",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "minimumReleaseAge=0\n")],
            1,
        ),
        (
            "aube .npmrc minimum-release-age 0",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "minimum-release-age=0\n")],
            1,
        ),
        (
            "aube .npmrc minimum-release-age 60",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "minimum-release-age=60\n")],
            0,
        ),
        (
            "aube .npmrc 0, the workspace file wins",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "minimumReleaseAge=0\n"), ("aube-workspace.yaml", "minimumReleaseAge: 1440\n")],
            0,
        ),
        (
            "aube .npmrc 1440, the workspace file wins",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "minimumReleaseAge=1440\n"), ("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            1,
        ),
        (
            "aube the min-release-age of npm is not read",
            src(wf("", run("aube add left-pad"))),
            &[(".npmrc", "min-release-age=0\n")],
            0,
        ),
        (
            "aube .npmrc of the working directory",
            src(wf("", "      - run: aube add left-pad\n        working-directory: web\n")),
            &[("web/.npmrc", "minimumReleaseAge=0\n")],
            1,
        ),
        (
            "aube .npmrc of another directory",
            src(wf("", "      - run: aube add left-pad\n        working-directory: web\n")),
            &[("other/.npmrc", "minimumReleaseAge=0\n")],
            0,
        ),
        ("aube env off", src(wf("env:\n  AUBE_MINIMUM_RELEASE_AGE: 0\n", run("aube add left-pad"))), &[], 1),
        (
            "aube npm_config env off",
            src(wf("env:\n  npm_config_minimum_release_age: 0\n", run("aube add left-pad"))),
            &[],
            1,
        ),
        (
            "aube NPM_CONFIG env off, step",
            src(wf(
                "",
                "      - run: aube add left-pad\n        env:\n          NPM_CONFIG_MINIMUM_RELEASE_AGE: '0'\n",
            )),
            &[],
            1,
        ),
        ("aube env on", src(wf("env:\n  AUBE_MINIMUM_RELEASE_AGE: 60\n", run("aube add left-pad"))), &[], 0),
        (
            "aube env on over a file that is off",
            src(wf("env:\n  AUBE_MINIMUM_RELEASE_AGE: 60\n", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 0\n")],
            0,
        ),
        (
            "aube env off over a file that is on",
            src(wf("env:\n  AUBE_MINIMUM_RELEASE_AGE: 0\n", run("aube add left-pad"))),
            &[("aube-workspace.yaml", "minimumReleaseAge: 1440\n")],
            1,
        ),
        (
            "aube the min-release-age env of npm is not read",
            src(wf("env:\n  npm_config_min_release_age: 0\n", run("aube add left-pad"))),
            &[],
            0,
        ),
        (
            "aube config set off",
            src(wf("", run("aube config set minimumReleaseAge 0") + run("aube add left-pad"))),
            &[],
            1,
        ),
        (
            "aube config set on",
            src(wf(
                "",
                run("aube config set minimumReleaseAge 0")
                    + run("aube config set minimumReleaseAge 60")
                    + run("aube add left-pad"),
            )),
            &[],
            0,
        ),
        (
            "aube config set exclude",
            src(wf("", run("aube config set minimumReleaseAgeExclude left-pad") + run("aube add left-pad"))),
            &[],
            0,
        ),
        (
            "the age of aube for npm",
            src(wf("env:\n  AUBE_MINIMUM_RELEASE_AGE: 60\n", run("npm install left-pad"))),
            &[],
            1,
        ),
        (
            "the age of aube for pnpm 11",
            src(wf("", run("pnpm add left-pad"))),
            &[
                ("package.json", r#"{"packageManager": "pnpm@11.0.0"}"#),
                ("aube-workspace.yaml", "minimumReleaseAge: 0\n"),
            ],
            0,
        ),
    ];
    check_cases(cases, "however new");
}

#[test]
fn release_age_not_reported_without_the_pedantic_option() {
    let msgs = lint(&wf("", run("pip install requests")).0, DEFAULT, Some(&[]));
    assert_eq!(count(&msgs, "however new"), 0, "{msgs:?}");
}

/// A workflow linted on its own: no file tells about a cooldown, and a manifest install may have a lock file.
#[test]
fn release_age_without_a_project() {
    let src = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: pip install requests\n      - run: npm install\n      - run: npm install left-pad\n";
    let msgs = lint(src, "profile: pedantic\n", None);
    let lines: Vec<&str> =
        msgs.iter().filter(|m| m.contains("however new")).map(|m| m.split(':').next().unwrap()).collect();
    assert_eq!(lines, ["6", "8"], "{msgs:?}");
}

/// `TestUnlockedInstallLifecycleScripts`: the pedantic finding about lifecycle scripts reads the repository to find
/// out whether someone already chose.
#[test]
fn lifecycle_scripts() {
    let cases: Vec<Case> = vec![
        ("npm ci", src(wf("", run("npm ci"))), &[], 1),
        ("npm install", src(wf("", run("npm install"))), &[], 1),
        ("npm install of a package", src(wf("", run("npm install left-pad@1.3.0"))), &[], 1),
        ("npm i", src(wf("", run("npm i --no-fund"))), &[], 1),
        ("yarn", src(wf("", run("yarn"))), &[], 1),
        ("yarn install", src(wf("", run("yarn install --frozen-lockfile"))), &[], 1),
        ("yarn add", src(wf("", run("yarn add left-pad"))), &[], 1),
        ("bun install", src(wf("", run("bun install --frozen-lockfile"))), &[], 1),
        ("bun ci", src(wf("", run("bun ci"))), &[], 1),
        // aube runs no script of a dependency unless allowBuilds or its built-in list of trusted packages allow it, so only
        // an opt out of that is reported
        ("aube install", src(wf("", run("aube install"))), &[], 0),
        ("aube ci", src(wf("", run("aube ci"))), &[], 0),
        ("aube add", src(wf("", run("aube add left-pad"))), &[], 0),
        (
            "aube allowBuilds without a wildcard",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  esbuild: true\n  sharp: true\n")],
            0,
        ),
        (
            "aube --dangerously-allow-all-builds",
            src(wf("", run("aube install --dangerously-allow-all-builds"))),
            &[],
            1,
        ),
        ("aube i --dangerously-allow-all-builds", src(wf("", run("aube i --dangerously-allow-all-builds"))), &[], 1),
        (
            "aube add --dangerously-allow-all-builds",
            src(wf("", run("aube add --dangerously-allow-all-builds left-pad"))),
            &[],
            1,
        ),
        (
            "aube ci ignores --dangerously-allow-all-builds",
            src(wf("", run("aube ci --dangerously-allow-all-builds"))),
            &[],
            0,
        ),
        (
            "aube --dangerously-allow-all-builds=false",
            src(wf("", run("aube install --dangerously-allow-all-builds=false"))),
            &[],
            0,
        ),
        (
            "aube --dangerously-allow-all-builds --ignore-scripts",
            src(wf("", run("aube install --dangerously-allow-all-builds --ignore-scripts"))),
            &[],
            0,
        ),
        (
            "aube env on, step",
            src(wf("", run("aube install\n        env:\n          AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: true"))),
            &[],
            1,
        ),
        (
            "aube npm_config env on, workflow",
            src(wf("env:\n  npm_config_dangerously_allow_all_builds: 'true'\n", run("aube install"))),
            &[],
            1,
        ),
        (
            "aube NPM_CONFIG env on, workflow",
            src(wf("env:\n  NPM_CONFIG_DANGEROUSLY_ALLOW_ALL_BUILDS: 1\n", run("aube install"))),
            &[],
            1,
        ),
        ("aube env off", src(wf("env:\n  AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: false\n", run("aube install"))), &[], 0),
        (
            "aube env is an expression",
            src(wf("env:\n  AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: ${{ vars.ALL }}\n", run("aube install"))),
            &[],
            0,
        ),
        (
            "aube env on, ignore-scripts on",
            src(wf(
                "env:\n  AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: true\n  AUBE_IGNORE_SCRIPTS: true\n",
                run("aube install"),
            )),
            &[],
            0,
        ),
        (
            "aube env on, npm_config_ignore_scripts on",
            src(wf(
                "env:\n  AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: true\n  npm_config_ignore_scripts: true\n",
                run("aube install"),
            )),
            &[],
            0,
        ),
        ("aube env of the command", src(wf("", run("AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS=1 aube install"))), &[], 1),
        (
            "aube env of the command with ignore-scripts",
            src(wf("", run("AUBE_IGNORE_SCRIPTS=true AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS=1 aube install"))),
            &[],
            0,
        ),
        ("aube AUBE_IGNORE_SCRIPTS is not read by npm", src(wf("", run("AUBE_IGNORE_SCRIPTS=true npm ci"))), &[], 1),
        (
            "aube env of an earlier command is not the environment of the next",
            src(wf("", run("AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS=1 aube install") + run("aube add left-pad"))),
            &[],
            1,
        ),
        ("aube export", src(wf("", block(&["export AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS=true", "aube install"]))), &[], 1),
        (
            "aube GITHUB_ENV",
            src(wf("", run(r#"echo "AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS=true" >> "$GITHUB_ENV""#) + run("aube install"))),
            &[],
            1,
        ),
        (
            "aube the flag beats the environment",
            src(wf(
                "env:\n  AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS: true\n",
                run("aube install --dangerously-allow-all-builds=false"),
            )),
            &[],
            0,
        ),
        (
            "aube config set before",
            src(wf("", run("aube config set dangerouslyAllowAllBuilds true") + run("aube install"))),
            &[],
            1,
        ),
        (
            "aube config set --location project before",
            src(wf("", block(&["aube config set --local dangerously-allow-all-builds true", "aube install"]))),
            &[],
            1,
        ),
        (
            "aube config set after",
            src(wf("", block(&["aube install", "aube config set dangerouslyAllowAllBuilds true"]))),
            &[],
            0,
        ),
        (
            "aube config set false",
            src(wf("", run("aube config set dangerouslyAllowAllBuilds false") + run("aube install"))),
            &[],
            0,
        ),
        (
            "aube .npmrc written by the job",
            src(wf("", run(r#"echo "dangerouslyAllowAllBuilds=true" >> .npmrc"#) + run("aube install"))),
            &[],
            1,
        ),
        (
            "aube .npmrc only printed",
            src(wf("", run(r#"echo "dangerouslyAllowAllBuilds=true""#) + run("aube install"))),
            &[],
            0,
        ),
        (
            ".npmrc dangerouslyAllowAllBuilds",
            src(wf("", run("aube install"))),
            &[(".npmrc", "dangerouslyAllowAllBuilds=true\n")],
            1,
        ),
        (
            ".npmrc dangerously-allow-all-builds",
            src(wf("", run("aube install"))),
            &[(".npmrc", "dangerously-allow-all-builds=true\n")],
            1,
        ),
        (
            ".npmrc dangerouslyAllowAllBuilds false",
            src(wf("", run("aube install"))),
            &[(".npmrc", "dangerouslyAllowAllBuilds=false\n")],
            0,
        ),
        (
            ".npmrc dangerouslyAllowAllBuilds with ignore-scripts",
            src(wf("", run("aube install"))),
            &[(".npmrc", "dangerouslyAllowAllBuilds=true\nignore-scripts=true\n")],
            0,
        ),
        (
            ".npmrc dangerouslyAllowAllBuilds with ignoreScripts",
            src(wf("", run("aube install"))),
            &[(".npmrc", "dangerouslyAllowAllBuilds=true\nignoreScripts=true\n")],
            0,
        ),
        (
            "aube-workspace.yaml ignoreScripts",
            src(wf("", run("aube install --dangerously-allow-all-builds"))),
            &[("aube-workspace.yaml", "ignoreScripts: true\n")],
            0,
        ),
        (
            "pnpm-workspace.yaml ignoreScripts",
            src(wf("", run("aube install --dangerously-allow-all-builds"))),
            &[("pnpm-workspace.yaml", "ignoreScripts: true\n")],
            0,
        ),
        (
            "the .npmrc of the working directory",
            src(wf("", "      - run: aube install\n        working-directory: web\n")),
            &[("web/.npmrc", "dangerouslyAllowAllBuilds=true\n")],
            1,
        ),
        (
            "the .npmrc of another directory",
            src(wf("", "      - run: aube install\n        working-directory: web\n")),
            &[("other/.npmrc", "dangerouslyAllowAllBuilds=true\n")],
            0,
        ),
        (
            "allowBuilds wildcard",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  \"*\": true\n")],
            1,
        ),
        (
            "allowBuilds wildcard in single quotes",
            src(wf("", run("aube install"))),
            &[(
                "aube-workspace.yaml",
                "packages:\n  - a\nallowBuilds:\n  esbuild: true\n  '*': true\nminimumReleaseAge: 1\n",
            )],
            1,
        ),
        (
            "allowBuilds wildcard as a flow mapping",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {\"*\": true}\n")],
            1,
        ),
        (
            "allowBuilds wildcard denied",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  \"*\": false\n")],
            0,
        ),
        (
            "allowBuilds scope wildcard as a flow mapping",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {\"@babel/*\": true}\n")],
            0,
        ),
        (
            "allowBuilds scope wildcard next to esbuild as a flow mapping",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {esbuild: true, '@babel/*': true}\n")],
            0,
        ),
        (
            "allowBuilds wildcard after other entries as a flow mapping",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {esbuild: true, \"*\": true}\n")],
            1,
        ),
        (
            "allowBuilds wildcard denied as a flow mapping",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {\"*\": false}\n")],
            0,
        ),
        (
            "allowBuilds wildcard as a flow mapping over lines",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {\n  esbuild: true,\n  \"*\": true\n}\n")],
            1,
        ),
        (
            "allowBuilds wildcard as an unquoted key",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  '*': true\n")],
            1,
        ),
        (
            "allowBuilds with a comment on the line",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: # reviewed\n  \"*\": true\n")],
            1,
        ),
        (
            "allowBuilds with a comment, no wildcard",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:   # reviewed\n  esbuild: true\n")],
            0,
        ),
        (
            "allowBuilds wildcard with a comment on the entry",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  \"*\": true # everything\n")],
            1,
        ),
        (
            "allowBuilds flow mapping with a comment",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds: {\"*\": true} # everything\n")],
            1,
        ),
        (
            "allowBuilds scope wildcard",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  \"@babel/*\": true\n")],
            0,
        ),
        (
            "a wildcard of another map",
            src(wf("", run("aube install"))),
            &[("aube-workspace.yaml", "overrides:\n  \"*\": true\nallowBuilds:\n  esbuild: true\n")],
            0,
        ),
        (
            "allowBuilds wildcard in pnpm-workspace.yaml",
            src(wf("", run("aube install"))),
            &[("pnpm-workspace.yaml", "allowBuilds:\n  \"*\": true\n")],
            1,
        ),
        (
            "pnpm-workspace.yaml is ignored next to aube-workspace.yaml",
            src(wf("", run("aube install"))),
            &[
                ("pnpm-workspace.yaml", "allowBuilds:\n  \"*\": true\n"),
                ("aube-workspace.yaml", "allowBuilds:\n  esbuild: true\n"),
            ],
            0,
        ),
        (
            "allowBuilds wildcard in package.json aube",
            src(wf("", run("aube install"))),
            &[("package.json", r#"{"aube": {"allowBuilds": {"*": true}}}"#)],
            1,
        ),
        (
            "allowBuilds wildcard in package.json pnpm",
            src(wf("", run("aube install"))),
            &[("package.json", r#"{"pnpm": {"allowBuilds": {"*": true}}}"#)],
            1,
        ),
        (
            "allowBuilds in package.json without a wildcard",
            src(wf("", run("aube install"))),
            &[("package.json", r#"{"aube": {"allowBuilds": {"esbuild": true}}}"#)],
            0,
        ),
        (
            "the wildcard of another tool",
            src(wf("", run("pnpm install --frozen-lockfile"))),
            &[("aube-workspace.yaml", "allowBuilds:\n  \"*\": true\n")],
            0,
        ),
        (
            "aube dangerously flag after a cd",
            src(wf("", run("cd web && aube install --dangerously-allow-all-builds"))),
            &[],
            0,
        ),
        ("after &&", src(wf("", run("echo hi && npm ci"))), &[], 1),
        // the command line decides
        ("--ignore-scripts", src(wf("", run("npm ci --ignore-scripts"))), &[], 0),
        ("--ignore-scripts=true", src(wf("", run("npm ci --ignore-scripts=true"))), &[], 0),
        ("--ignore-scripts=false", src(wf("", run("npm ci --ignore-scripts=false"))), &[], 1),
        ("--no-ignore-scripts", src(wf("", run("npm ci --ignore-scripts --no-ignore-scripts"))), &[], 1),
        ("a flag that is not known", src(wf("", run("npm ci --ignore-scripts=$IGNORE"))), &[], 0),
        ("yarn --ignore-scripts", src(wf("", run("yarn install --ignore-scripts"))), &[], 0),
        ("yarn --mode=skip-build", src(wf("", run("yarn install --immutable --mode=skip-build"))), &[], 0),
        ("yarn --mode skip-build", src(wf("", run("yarn install --mode skip-build"))), &[], 0),
        ("bun --ignore-scripts", src(wf("", run("bun install --ignore-scripts"))), &[], 0),
        ("the lock file only", src(wf("", run("npm install --package-lock-only"))), &[], 0),
        ("dry run", src(wf("", run("npm install --dry-run"))), &[], 0),
        // commands that run no scripts of dependencies, or are not this kind of install
        ("global install", src(wf("", run("npm install -g typescript"))), &[], 0),
        ("npx", src(wf("", run("npx prettier --check ."))), &[], 0),
        ("pnpm", src(wf("", run("pnpm install --frozen-lockfile"))), &[], 0),
        ("npm run", src(wf("", run("npm run build"))), &[], 0),
        ("npm test", src(wf("", run("npm test"))), &[], 0),
        ("pip", src(wf("", run("pip install requests==2.0.0"))), &[], 0),
        // the workflow decides
        (
            "env of the step",
            src(wf("", run("npm ci\n        env:\n          npm_config_ignore_scripts: true"))),
            &[],
            0,
        ),
        (
            "env of the workflow, upper case",
            src(wf("env:\n  NPM_CONFIG_IGNORE_SCRIPTS: 'true'\n", run("npm ci"))),
            &[],
            0,
        ),
        ("env set to false", src(wf("env:\n  npm_config_ignore_scripts: false\n", run("npm ci"))), &[], 1),
        ("yarn env", src(wf("env:\n  YARN_ENABLE_SCRIPTS: false\n", run("yarn install"))), &[], 0),
        ("npm config set before", src(wf("", run("npm config set ignore-scripts true") + run("npm ci"))), &[], 0),
        ("npm config set after", src(wf("", run("npm ci") + run("npm config set ignore-scripts true"))), &[], 1),
        ("echo into npmrc", src(wf("", run(r#"echo "ignore-scripts=true" >> ~/.npmrc"#) + run("npm ci"))), &[], 0),
        ("npm config set with =", src(wf("", run("npm config set ignore-scripts=true") + run("npm ci"))), &[], 0),
        ("npm config set underscore", src(wf("", run("npm config set ignore_scripts true") + run("npm ci"))), &[], 0),
        ("overwrite npmrc", src(wf("", run(r#"echo ignore-scripts=true > .npmrc"#) + run("npm ci"))), &[], 0),
        ("tee into npmrc", src(wf("", run(r#"echo ignore-scripts=true | tee -a .npmrc"#) + run("npm ci"))), &[], 0),
        (
            "heredoc into npmrc",
            src(wf("", block(&["cat >> .npmrc <<EOF", "ignore-scripts=true", "EOF"]) + run("npm ci"))),
            &[],
            0,
        ),
        // the setting has to be written by the command that writes the .npmrc
        (
            "auth write and a later echo",
            src(wf(
                "",
                block(&[
                    r#"echo "//registry.npmjs.org/:_authToken=x" >> .npmrc"#,
                    r#"echo "ignore-scripts=true""#,
                    "npm ci",
                ]),
            )),
            &[],
            1,
        ),
        (
            "auth write and a later comment",
            src(wf(
                "",
                block(&[r#"echo "//registry.npmjs.org/:_authToken=x" >> .npmrc"#, "# ignore-scripts=true", "npm ci"]),
            )),
            &[],
            1,
        ),
        (
            "auth write in a heredoc and a later echo",
            src(wf(
                "",
                block(&[
                    "cat >> .npmrc <<EOF",
                    "//registry.npmjs.org/:_authToken=x",
                    "EOF",
                    "echo ignore-scripts=true",
                    "npm ci",
                ]),
            )),
            &[],
            1,
        ),
        (
            "setting in the heredoc after other lines",
            src(wf("", block(&["cat >> .npmrc <<EOF", "fund=false", "ignore-scripts=true", "EOF", "npm ci"]))),
            &[],
            0,
        ),
        ("wrapper env", src(wf("", run("env npm_config_ignore_scripts=true npm ci"))), &[], 0),
        (
            "wrapper env with other variables",
            src(wf("", run("env CI=1 npm_config_ignore_scripts=true npm ci"))),
            &[],
            0,
        ),
        ("wrapper sudo -E env", src(wf("", run("sudo -E env npm_config_ignore_scripts=true npm ci"))), &[], 0),
        ("wrapper env set to false", src(wf("", run("env npm_config_ignore_scripts=false npm ci"))), &[], 1),
        ("wrapper env of another variable", src(wf("", run("env CI=1 npm ci"))), &[], 1),
        ("an argument that looks like the variable", src(wf("", run("npm ci npm_config_ignore_scripts=true"))), &[], 1),
        ("exported variable", src(wf("", block(&["export npm_config_ignore_scripts=true", "npm ci"]))), &[], 0),
        ("variable of the command", src(wf("", run("npm_config_ignore_scripts=true npm ci"))), &[], 0),
        ("set to false in a script", src(wf("", run("npm config set ignore-scripts false") + run("npm ci"))), &[], 1),
        // a text that only prints the setting does not set it
        ("echo of the setting", src(wf("", run(r#"echo "ignore-scripts=true""#) + run("npm ci"))), &[], 1),
        (
            "echo of the setting into a file",
            src(wf("", run(r#"echo "ignore-scripts=true" > notes.txt"#) + run("npm ci"))),
            &[],
            1,
        ),
        ("config get", src(wf("", run("npm config get ignore-scripts true") + run("npm ci"))), &[], 1),
        // in the script of the install itself only what comes before it counts
        (
            "set before in the same script",
            src(wf("", block(&["npm config set ignore-scripts true", "npm ci"]))),
            &[],
            0,
        ),
        ("set after in the same script", src(wf("", block(&["npm ci", "npm config set ignore-scripts true"]))), &[], 1),
        (
            "npmrc after in the same script",
            src(wf("", block(&["npm ci", "echo ignore-scripts=true >> .npmrc"]))),
            &[],
            1,
        ),
        // the files of the repository decide
        (".npmrc ignore-scripts", src(wf("", run("npm ci"))), &[(".npmrc", "ignore-scripts=true\n")], 0),
        (
            ".npmrc with spaces and quotes",
            src(wf("", run("npm ci"))),
            &[(".npmrc", "; comment\nignore-scripts = \"true\"\n")],
            0,
        ),
        (".npmrc with underscores", src(wf("", run("npm ci"))), &[(".npmrc", "ignore_scripts=true\n")], 0),
        (".npmrc without a value", src(wf("", run("npm ci"))), &[(".npmrc", "ignore-scripts\n")], 0),
        (".npmrc ignore-scripts false", src(wf("", run("npm ci"))), &[(".npmrc", "ignore-scripts=false\n")], 1),
        (
            ".npmrc with the setting later turned off",
            src(wf("", run("npm ci"))),
            &[(".npmrc", "ignore-scripts=true\nignore-scripts=false\n")],
            1,
        ),
        (".npmrc commented out", src(wf("", run("npm ci"))), &[(".npmrc", "#ignore-scripts=true\n")], 1),
        (
            ".npmrc of the working directory",
            src(wf("", "      - run: npm ci\n        working-directory: web\n")),
            &[("web/.npmrc", "ignore-scripts=true\n")],
            0,
        ),
        (
            ".npmrc of another directory",
            src(wf("", "      - run: npm ci\n        working-directory: web\n")),
            &[("other/.npmrc", "ignore-scripts=true\n")],
            1,
        ),
        (
            ".npmrc of the job working directory",
            src(
                "name: CI\non: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    defaults:\n      run:\n        working-directory: web\n    steps:\n"
                    + run("npm ci"),
            ),
            &[("web/.npmrc", "ignore-scripts=true\n")],
            0,
        ),
        (
            "--prefix names the directory",
            src(wf("", run("npm ci --prefix web"))),
            &[("web/.npmrc", "ignore-scripts=true\n")],
            0,
        ),
        (
            "cd leaves the directory unknown",
            src(wf("", run("cd web && npm ci"))),
            &[("web/.npmrc", "ignore-scripts=true\n")],
            0,
        ),
        ("cd without a config", src(wf("", run("cd web && npm ci"))), &[("web/.npmrc", "ignore-scripts=false\n")], 0),
        ("yarn reads .npmrc", src(wf("", run("yarn install"))), &[(".npmrc", "ignore-scripts=true\n")], 0),
        ("bun reads .npmrc", src(wf("", run("bun install"))), &[(".npmrc", "ignore-scripts=true\n")], 0),
        (
            "npm allow list",
            src(wf("", run("npm ci"))),
            &[("package.json", r#"{"allowScripts": {"esbuild@0.24.2": true}}"#)],
            0,
        ),
        (
            "bun trustedDependencies",
            src(wf("", run("bun install"))),
            &[("package.json", r#"{"trustedDependencies": ["esbuild"]}"#)],
            0,
        ),
        (
            "bun empty trustedDependencies",
            src(wf("", run("bun install"))),
            &[("package.json", r#"{"trustedDependencies": []}"#)],
            0,
        ),
        (
            "bun without trustedDependencies",
            src(wf("", run("bun install"))),
            &[("package.json", r#"{"name": "x"}"#)],
            1,
        ),
        ("bunfig", src(wf("", run("bun install"))), &[("bunfig.toml", "[install]\nignoreScripts = true\n")], 0),
        (
            "trustedDependencies is bun's",
            src(wf("", run("npm ci"))),
            &[("package.json", r#"{"trustedDependencies": ["esbuild"]}"#)],
            1,
        ),
        ("yarn enableScripts false", src(wf("", run("yarn install"))), &[(".yarnrc.yml", "enableScripts: false\n")], 0),
        ("yarn enableScripts true", src(wf("", run("yarn install"))), &[(".yarnrc.yml", "enableScripts: true\n")], 1),
        (
            "yarn 4.2",
            src(wf("", run("yarn install"))),
            &[
                (".yarnrc.yml", "nodeLinker: node-modules\n"),
                ("package.json", r#"{"packageManager": "yarn@4.2.1+sha256.abc"}"#),
            ],
            1,
        ),
        (
            "yarn 4.14 defaults to no scripts",
            src(wf("", run("yarn install"))),
            &[(".yarnrc.yml", "nodeLinker: node-modules\n"), ("package.json", r#"{"packageManager": "yarn@4.14.0"}"#)],
            0,
        ),
        (
            "yarn 6 defaults to no scripts",
            src(wf("", run("yarn install"))),
            &[("package.json", r#"{"packageManager": "yarn@6.0.0"}"#)],
            0,
        ),
        ("yarn 1", src(wf("", run("yarn install"))), &[("package.json", r#"{"packageManager": "yarn@1.22.22"}"#)], 1),
        (
            "yarn 2+ of an unknown version",
            src(wf("", run("yarn install"))),
            &[(".yarnrc.yml", "nodeLinker: node-modules\n")],
            1,
        ),
        (
            "yarn 3",
            src(wf("", run("yarn install"))),
            &[(".yarnrc.yml", "nodeLinker: node-modules\n"), ("package.json", r#"{"packageManager": "yarn@3.8.7"}"#)],
            1,
        ),
        ("a package.json that is not valid", src(wf("", run("npm ci"))), &[("package.json", r#"{"#)], 1),
    ];
    check_cases(cases, "lifecycle scripts");
}

#[test]
fn lifecycle_scripts_not_reported_without_the_pedantic_option() {
    let msgs = lint(&wf("", run("npm ci")).0, DEFAULT, Some(&[]));
    assert_eq!(count(&msgs, "lifecycle scripts"), 0, "{msgs:?}");
}

/// `TestUnlockedInstallLifecycleScriptsWithoutAProject`: a workflow that is linted on its own has no files to look
/// at: the install is reported unless the command line says otherwise.
#[test]
fn lifecycle_scripts_without_a_project() {
    let src = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm ci\n      - run: npm ci --ignore-scripts\n      - run: cd web && npm ci\n";
    let msgs = lint(src, "profile: pedantic\n", None);
    let lines: Vec<&str> =
        msgs.iter().filter(|m| m.contains("lifecycle scripts")).map(|m| m.split(':').next().unwrap()).collect();
    assert_eq!(lines, ["6"], "{msgs:?}");
}

/// `TestUnlockedInstallNeedsALockFileInTheRepository` (profile_test.go).
#[test]
fn needs_a_lock_file_in_the_repository() {
    let wf = |run: &str, extra: &str| {
        format!(
            "name: CI\non: push\npermissions: {{}}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    steps:\n      - run: {run}\n{extra}"
        )
    };
    let cases: &[(&str, &str, &str, &[&str], usize)] = &[
        ("npm install without a lock file", "npm install", "", &[], 0),
        ("npm install with package-lock.json", "npm install", "", &["package-lock.json"], 1),
        ("npm install with npm-shrinkwrap.json", "npm install", "", &["npm-shrinkwrap.json"], 1),
        ("npm ci", "npm ci", "", &["package-lock.json"], 0),
        ("npm install of a package", "npm install -g eslint", "", &["package-lock.json"], 0),
        ("the lock file of another tool", "npm install", "", &["yarn.lock"], 0),
        ("yarn install with yarn.lock", "yarn install", "", &["yarn.lock"], 1),
        ("yarn with yarn.lock", "yarn", "", &["yarn.lock"], 1),
        ("yarn immutable", "yarn install --immutable", "", &["yarn.lock"], 0),
        ("yarn without yarn.lock", "yarn install", "", &[], 0),
        ("pnpm not frozen", "pnpm install --no-frozen-lockfile", "", &["pnpm-lock.yaml"], 1),
        ("pnpm not frozen without a lock file", "pnpm install --no-frozen-lockfile", "", &[], 0),
        ("pnpm install", "pnpm install", "", &["pnpm-lock.yaml"], 0),
        ("aube not frozen", "aube install --no-frozen-lockfile", "", &["aube-lock.yaml"], 1),
        ("aube not frozen with the lock file of pnpm", "aube install --no-frozen-lockfile", "", &["pnpm-lock.yaml"], 1),
        ("aube not frozen with a bun.lock", "aube i --prefer-frozen-lockfile", "", &["bun.lock"], 1),
        ("aube fixing the lock file", "aube install --fix-lockfile", "", &["aube-lock.yaml"], 1),
        ("aube not frozen without a lock file", "aube install --no-frozen-lockfile", "", &[], 0),
        ("aube install is frozen by CI", "aube install", "", &["aube-lock.yaml"], 0),
        ("aube ci", "aube ci", "", &["aube-lock.yaml"], 0),
        ("aube frozen", "aube install --frozen-lockfile", "", &["aube-lock.yaml"], 0),
        (
            "aube working directory with the lock file",
            "aube install --no-frozen-lockfile",
            "        working-directory: web\n",
            &["web/aube-lock.yaml"],
            1,
        ),
        (
            "working directory with the lock file",
            "npm install",
            "        working-directory: web\n",
            &["web/package-lock.json"],
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (name, run, extra, files, want) in cases {
        let files: Vec<(&str, &str)> = files.iter().map(|f| (*f, "{}\n")).collect();
        let msgs = lint(&wf(run, extra), DEFAULT, Some(&files));
        if msgs.len() != *want {
            failed.push(format!("{name}: want {want} findings, got {msgs:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));

    // The pedantic option reports them without a lock file too
    for run in [
        "npm install --ignore-scripts",
        "yarn install --ignore-scripts",
        "bun install --ignore-scripts",
        "pip install -r requirements.txt",
    ] {
        let w = wf(
            run,
            "        env:\n          npm_config_min_release_age: 7\n          YARN_NPM_MINIMAL_AGE_GATE: 3d\n          PIP_UPLOADED_PRIOR_TO: P7D\n",
        );
        let msgs = lint(&w, PEDANTIC, Some(&[("bunfig.toml", "[install]\nminimumReleaseAge = 259200\n")]));
        assert_eq!(msgs.len(), 1, "{run} with pedantic: {msgs:?}");
    }
}

/// `TestBatchDPedanticOption` for unlocked-install: the pedantic findings need the option, or the pedantic profile
/// without `pedantic: false`.
#[test]
fn pedantic_option() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm install\n      - uses: stefanzweifel/git-auto-commit-action@v5\n      - run: pip install requests\n";
    let n = |cfg: &str| lint(src, cfg, Some(&[])).len();
    assert_eq!(n("rules:\n  unlocked-install: error\n"), 0);
    assert_ne!(n("rules:\n  unlocked-install:\n    level: error\n    pedantic: true\n"), 0);
    assert_ne!(n("profile: pedantic\nrules:\n  unlocked-install: error\n"), 0);
    assert_eq!(n("profile: pedantic\nrules:\n  unlocked-install:\n    level: error\n    pedantic: false\n"), 0);
}

/// `TestBatchDNoFindings` for unlocked-install: the fixtures of testdata/ok/batch_d_*.yaml have no finding.
#[test]
fn batch_d_no_findings() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/ok");
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if !name.starts_with("batch_d_") || !name.ends_with(".yaml") {
            continue;
        }
        n += 1;
        let msgs = lint(&std::fs::read_to_string(&p).unwrap(), PEDANTIC, Some(&[]));
        assert!(msgs.is_empty(), "{name}: {msgs:?}");
    }
    assert!(n > 0);
}

/// The finding of `cargo install` without --locked, and the positions of a finding: the range of the command.
#[test]
fn cargo_install() {
    let msgs = lint(&wf("", run("cargo install cargo-edit") + run("cargo install --locked x")).0, DEFAULT, None);
    assert_eq!(
        msgs,
        [
            "12:14: \"cargo install\" without --locked builds with the newest dependencies that match the crate instead of the ones in its Cargo.lock, so a new release of any dependency reaches the workflow. add --locked"
        ]
    );
}

/// `TestUnlockedInstallFix`: the fix inserts --locked after "install". It is unsafe, it works in every form of scalar
/// where the position of the word is known, and it leaves the other forms alone. Afterwards the file lints clean.
#[test]
fn unlocked_install_fix() {
    use jactionlint_fix::engine::{FixMode, apply_fixes};
    let head =
        "# こんにちは: multi-byte characters in front\non: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests = [
        ("plain", "      - run: cargo install ripgrep\n", "      - run: cargo install --locked ripgrep\n"),
        (
            "double quoted",
            "      - run: \"cargo install ripgrep\"\n",
            "      - run: \"cargo install --locked ripgrep\"\n",
        ),
        ("single quoted", "      - run: 'cargo install ripgrep'\n", "      - run: 'cargo install --locked ripgrep'\n"),
        (
            "literal block",
            "      - run: |\n          set -e\n          cargo install ripgrep\n",
            "      - run: |\n          set -e\n          cargo install --locked ripgrep\n",
        ),
        (
            "literal block, strip",
            "      - run: |-\n          cargo install ripgrep\n",
            "      - run: |-\n          cargo install --locked ripgrep\n",
        ),
        (
            "two commands on a line",
            "      - run: cargo install a && cargo install b\n",
            "      - run: cargo install --locked a && cargo install --locked b\n",
        ),
        ("flow mapping", "      - {run: cargo install ripgrep}\n", "      - {run: cargo install --locked ripgrep}\n"),
        (
            "wrapped in sudo",
            "      - run: sudo cargo install ripgrep\n",
            "      - run: sudo cargo install --locked ripgrep\n",
        ),
        (
            "multi-byte characters in the script",
            "      - run: |\n          echo こんにちは && cargo install ripgrep\n",
            "      - run: |\n          echo こんにちは && cargo install --locked ripgrep\n",
        ),
    ];
    for (name, step, want) in tests {
        for crlf in [false, true] {
            let (mut src, mut fixed) = (format!("{head}{step}"), format!("{head}{want}"));
            if crlf {
                src = src.replace('\n', "\r\n");
                fixed = fixed.replace('\n', "\r\n");
            }
            let errs = lint_errs(&src, DEFAULT, None);
            assert!(!errs.is_empty(), "{name}");
            for e in &errs {
                let f = e.fix.as_ref().unwrap_or_else(|| panic!("{name} crlf={crlf}: no fix: {e:?}"));
                assert!(f.unsafe_ && f.description == "Add --locked", "{name}: {f:?}");
            }
            // not applied unless it is asked for
            let (out, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
            assert!(n == 0 && out == src.as_bytes(), "{name} crlf={crlf}: the safe mode must not change the file");
            let (out, _) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
            let out = String::from_utf8(out).unwrap();
            assert_eq!(out, fixed, "{name} crlf={crlf}");
            assert!(lint_errs(&out, DEFAULT, None).is_empty(), "{name} crlf={crlf}: the fixed file still has errors");
        }
    }
}

/// `TestUnlockedInstallNoFix`: where the position of the word is not known for sure, no fix is attached and the
/// finding stays.
#[test]
fn unlocked_install_no_fix() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo 'install' ripgrep\n";
    let errs = lint_errs(src, DEFAULT, None);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].fix.is_none(), "{:?}", errs[0].fix);
    let why = errs[0].no_fix.as_ref().unwrap();
    assert_eq!(why.code, jactionlint_core::NoFixCode::UnsupportedShape);
    assert!(why.reason.starts_with("the command is not written in a way the fix can edit exactly"), "{why:?}");
    // `TestNoFixSites`: npm install is advice only, it has no fix and no reason
    let npm =
        "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm install\n";
    let errs = lint_errs(npm, PEDANTIC, None);
    assert!(!errs.is_empty() && errs.iter().all(|e| e.fix.is_none() && e.no_fix.is_none()), "{errs:?}");
    // without the source of the file
    let (w, _) = jactionlint_workflow::parse(src);
    let mut r = RuleUnlockedInstall::new(None, "");
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    let errs = r.base.take_errs();
    assert!(errs.len() == 1 && errs[0].fix.is_none(), "{errs:?}");
}

/// `TestUnlockedInstallFixInScalars`: the position of the word in a folded block, a multi-line plain scalar or a
/// quoted scalar with escapes is exact, so the fix is attached and inserts the flag right after "install".
#[test]
fn unlocked_install_fix_in_scalars() {
    let head = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    for (name, step) in [
        ("folded block", "      - run: >\n          cargo\n          install ripgrep\n"),
        ("multi-line plain scalar", "      - run: cargo\n          install ripgrep\n"),
        ("escape in a quoted scalar", "      - run: \"echo \\\"x\\\" && cargo install ripgrep\"\n"),
        ("single quote escape", "      - run: 'echo ''x'' && cargo install ripgrep'\n"),
    ] {
        let src = format!("{head}{step}");
        let errs = lint_errs(&src, DEFAULT, None);
        assert_eq!(errs.len(), 1, "{name}: {errs:?}");
        let f = errs[0].fix.as_ref().unwrap_or_else(|| panic!("{name}: no fix"));
        assert_eq!(f.edits.len(), 1, "{name}");
        let at = f.edits[0].start;
        assert!(src[..at].ends_with("install") && src[at..].starts_with(" ripgrep"), "{name}: {at}");
    }
}
