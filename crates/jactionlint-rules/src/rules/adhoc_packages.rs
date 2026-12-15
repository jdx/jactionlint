//! The port of rule_adhoc_packages.go: `run:` steps which install a package by name with a JavaScript package
//! manager (npm, yarn, pnpm, bun, aube) or a Ruby tool (gem, bundle add), outside of a manifest that produces a lock
//! file.

use std::sync::Arc;

use jactionlint_shell::runscript::{self, Command, Install, KIND_PATH, Word};
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Pos, Step, Workflow, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::quote;
use crate::support::helpers::rule_enabled;
use crate::support::run_context::{RunContext, script_origin};

/// `RuleAdhocPackages`: a package installed by name is usually not pinned, and even when it is, its dependencies are
/// resolved anew on every run.
pub struct RuleAdhocPackages {
    base: RuleBase,
    ctx: RunContext,
}

impl RuleAdhocPackages {
    pub fn new() -> RuleAdhocPackages {
        RuleAdhocPackages {
            base: RuleBase::new(
                "adhoc-packages",
                "Checks for packages installed by name outside of a lock file at \"run:\"",
            ),
            ctx: RunContext::default(),
        }
    }

    fn report_install(&mut self, c: &Command, tool: &str, instead: &str, start: Pos, end: Pos) {
        let mut resolved = "its version and its dependencies are resolved anew on every run";
        if c.installs().is_some_and(registry_packages_pinned) {
            // The version is fixed, but the packages it depends on are not
            resolved = "its dependencies are resolved anew on every run, although its version is pinned";
        }
        let e = self.base.error_id_at(
            "adhoc-packages",
            start,
            format!(
                "command {} installs a package outside of a lock file: {resolved}. add the package to {tool} and install with {instead}",
                quote(&format!("{} {}", c.name, c.verb()))
            ),
        );
        e.end_line = end.line;
        e.end_column = end.col;
    }

    /// `checkLines`: looks for installs in the scripts of the shells the analyzer does not parse (pwsh, powershell,
    /// cmd), line by line. A line that is a plain command (`npm install typescript`, the same words in every shell)
    /// is read like a bash command. A line with anything of the syntax of the shell, and the lines of a statement that
    /// go on over several lines, are left alone.
    fn check_lines(&mut self, run: &ExecRun) {
        if !matches!(self.ctx.shell_name(run).as_str(), "pwsh" | "powershell" | "cmd") {
            return;
        }
        let Some(r) = &run.run else { return };
        let locate = |off: usize| r.value_at(off);
        let origin = script_origin(r, Some(&locate));
        let mut off = 0;
        for (i, line) in r.value.split('\n').enumerate() {
            let line_start = off;
            off += line.len() + 1;
            let t = line.strip_suffix('\r').unwrap_or(line).trim_matches(go_space);
            if t.is_empty() || t.contains(|c| PWSH_SYNTAX.contains(c)) || t.ends_with(',') {
                continue;
            }
            let lead = line.find(t).unwrap_or_default();
            let Ok(s) = runscript::analyze(t, "bash") else { continue };
            for c in &s.commands {
                let Some((tool, instead)) = adhoc_install(c) else { continue };
                let pos = |offset: usize| {
                    if let Some((l, col)) = r.value_at(line_start + lead + offset) {
                        return Pos::new(l, col);
                    }
                    let p = origin.map(i + 1, lead + offset + 1);
                    Pos::new(p.line, p.col)
                };
                let (start, end) = (pos(c.loc.offset), pos(c.loc.end));
                self.report_install(c, tool, instead, start, end);
            }
        }
    }
}

impl Default for RuleAdhocPackages {
    fn default() -> RuleAdhocPackages {
        RuleAdhocPackages::new()
    }
}

/// `pwshSyntax`: the characters that make a line of a pwsh, powershell or cmd script more than a plain command with
/// words: variables, subexpressions, pipes, redirections, statement separators, escapes and blocks.
const PWSH_SYNTAX: &str = "$`;|&<>(){}%^";

/// `adhocInstall`: the command installs packages by name with a tool whose packages should come from a manifest and
/// a lock file. It returns the manifest to add the package to and the command to install from it.
fn adhoc_install(c: &Command) -> Option<(&'static str, &'static str)> {
    match c.name.as_str() {
        "bundle" => {
            // `bundle add` changes the lock file of the run
            if c.sub(0) == "add" && c.positional.len() > 1 {
                return Some(("the Gemfile and commit the Gemfile.lock", "`bundle install`"));
            }
            return None;
        }
        "gem" => {
            let in_ = c.installs()?;
            if in_.verb != "install" || !has_registry_package(in_) {
                return None;
            }
            return Some(("a Gemfile and commit the Gemfile.lock", "`bundle install`"));
        }
        _ => {}
    }
    if lerna_adds_package(c) {
        return Some((
            "the package.json of the package and commit the lock file",
            "the frozen lock file install of the package manager (`npm ci`, `yarn install --immutable`, `pnpm install --frozen-lockfile`)",
        ));
    }
    let in_ = c.installs()?;
    if in_.ecosystem != "npm" || in_.run || !has_registry_package(in_) {
        return None;
    }
    match c.tool.as_str() {
        "npm" => Some(("package.json and commit the package-lock.json", "`npm ci`")),
        "yarn" => Some((
            "package.json and commit the yarn.lock",
            "`yarn install --immutable` (or `--frozen-lockfile` for Yarn 1)",
        )),
        "pnpm" => Some(("package.json and commit the pnpm-lock.yaml", "`pnpm install --frozen-lockfile`")),
        "bun" => Some(("package.json and commit the lock file", "`bun ci`")),
        // aube keeps the lock file the project has (pnpm-lock.yaml, bun.lock, ...) and writes aube-lock.yaml otherwise
        "aube" => Some(("package.json and commit the lock file", "`aube ci`")),
        _ => None,
    }
}

/// `lernaValueFlags`: the options of `lerna add` (and the filter options it shares with the other commands) that take
/// the next word as their value.
const LERNA_VALUE_FLAGS: [&str; 9] = [
    "--scope",
    "--ignore",
    "--since",
    "--registry",
    "--concurrency",
    "--log-level",
    "--loglevel",
    "--npm-client",
    "--cwd",
];

/// `lernaAddsPackage`: the command is `lerna add pkg`, also started through yarn, pnpm, npx or `pnpm exec`, and the
/// package comes from a registry. A package given as a path installs from the checkout.
fn lerna_adds_package(c: &Command) -> bool {
    if !matches!(c.name.as_str(), "lerna" | "npx" | "bunx" | "pnpx" | "yarn" | "pnpm" | "npm") {
        return false; // `echo lerna add pkg` installs nothing
    }
    let mut argv: Vec<&Arc<Word>> = Vec::new();
    if c.name == "lerna" {
        // Go prepends the name word; a command named lerna has one
        argv.extend(c.name_word.as_ref());
    }
    argv.extend(c.args.iter());
    for (i, w) in argv.iter().enumerate() {
        if i > 1 {
            break;
        }
        if w.dynamic() || w.value != "lerna" {
            continue;
        }
        let rest = &argv[i + 1..];
        if rest.len() < 2 || rest[0].dynamic() || rest[0].value != "add" {
            return false;
        }
        let mut k = 1;
        while k < rest.len() {
            let a = rest[k];
            if !a.dynamic() && a.value.starts_with('-') && a.value != "-" {
                if LERNA_VALUE_FLAGS.contains(&a.value.as_str()) {
                    k += 1; // its value
                }
                k += 1;
                continue;
            }
            return !expands_list(Some(a)) && !a.value.starts_with('.') && !a.value.starts_with('/');
        }
        return false;
    }
    false
}

/// `hasRegistryPackage`: the install names a package from a registry, a repository or a URL. Local paths do not
/// count: `npm install .` and `npm install ./vendor/pkg` install from the checkout.
fn has_registry_package(in_: &Install) -> bool {
    in_.packages.iter().any(|p| !p.local && p.kind != KIND_PATH && !expands_list(Some(&p.word)))
}

/// `expandsList`: the word is a list of arguments the script builds, `"${filters[@]}"` or `"$@"`. What is in it is
/// not known: it holds the flags of the command as well as packages.
fn expands_list(w: Option<&Arc<Word>>) -> bool {
    let Some(w) = w else { return false };
    ["[@]}", "[*]}", "$@", "$*", "${@", "${*"].iter().any(|m| w.raw.contains(m))
}

/// `registryPackagesPinned`: every package of the install that comes from a registry is given an exact version
/// (`left-pad@1.3.0`, `gem install bundler -v 2.4.22`).
fn registry_packages_pinned(in_: &Install) -> bool {
    let mut n = 0;
    for p in &in_.packages {
        if p.local || p.kind == KIND_PATH {
            continue;
        }
        if !p.pinned || p.dynamic {
            return false;
        }
        n += 1;
    }
    n > 0
}

impl Pass for RuleAdhocPackages {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(a) = self.ctx.script(Some(run)) else {
            self.check_lines(run);
            return Ok(());
        };
        for c in &a.script.commands {
            if let Some((tool, instead)) = adhoc_install(c) {
                let (start, end) = a.command_range(c);
                self.report_install(c, tool, instead, start, end);
            }
        }
        Ok(())
    }
}

impl Rule for RuleAdhocPackages {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "adhoc-packages",
    ids: &["adhoc-packages"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "adhoc-packages") {
            return vec![];
        }
        vec![Box::new(RuleAdhocPackages::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::super::download_util::testing::{DEFAULT_PROFILE, download_workflow, lines, lint};
    use super::*;

    fn found(script: &str) -> Vec<usize> {
        lines(&lint(&FACTORY, &download_workflow(script), Some(DEFAULT_PROFILE)), "adhoc-packages")
    }

    #[test]
    fn installs() {
        let tests: &[(&str, &[usize])] = &[
            ("npm install typescript", &[7]),
            ("npm install", &[]),
            ("npm ci", &[]),
            ("npm install ./vendor/pkg", &[]),
            ("npm install \"${pkgs[@]}\"", &[]),
            ("yarn add left-pad", &[7]),
            ("pnpm add -D left-pad@1.3.0", &[7]),
            ("bun add zod", &[7]),
            ("gem install bundler", &[7]),
            ("bundle add rails", &[7]),
            ("bundle install", &[]),
            ("npx lerna add lodash --scope web", &[7]),
            ("lerna add lodash", &[7]),
            ("lerna add ./pkg", &[]),
            ("echo lerna add pkg", &[]),
            ("npx tsc", &[]),
        ];
        for (script, want) in tests {
            assert_eq!(found(script), *want, "{script}");
        }
    }

    #[test]
    fn pinned_message() {
        let errs = lint(&FACTORY, &download_workflow("npm install left-pad@1.3.0"), Some(DEFAULT_PROFILE));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("although its version is pinned"), "{}", errs[0].message);
        assert_eq!((errs[0].line, errs[0].column, errs[0].end_line, errs[0].end_column), (7, 11, 7, 37));
    }

    #[test]
    fn pwsh_lines() {
        let src = "on: push\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - run: |\n          npm install -g typescript\n          $x = 1; npm install y\n          gem install rake\n";
        let errs = lint(&FACTORY, src, Some(DEFAULT_PROFILE));
        assert_eq!(lines(&errs, "adhoc-packages"), [7, 9]);
        assert_eq!(errs[0].column, 11);
    }
}
