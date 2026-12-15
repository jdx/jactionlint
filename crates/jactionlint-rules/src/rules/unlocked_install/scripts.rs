//! The port of rule_unlocked_install_scripts.go: the pedantic finding of unlocked-install about lifecycle scripts.
//! npm, Yarn and bun installs run the preinstall, install and postinstall scripts of every dependency, which is how
//! npm worms spread. The check stays quiet when the command line, the workflow or the repository shows that someone
//! chose (`--ignore-scripts`, `npm_config_ignore_scripts`, `ignore-scripts=true` in .npmrc, an allow list, a Yarn
//! that runs no scripts by default, ...). pnpm is not reported; aube only when the project opted out of its allow
//! list (`--dangerously-allow-all-builds` and the same setting elsewhere, or an `allowBuilds` entry `"*": true`).

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_shell::runscript::{Command, Flag, Install, Script};
use jactionlint_workflow::ast::{Step, go_space};
use regex::Regex;

use super::RuleUnlockedInstall;
use super::cooldown::age_setting_on;
use crate::rules::repo_files::{Json, PackageJson, go_join};
use crate::support::helpers::quote;
use crate::support::run_context::AnalyzedRun;

// Go's \s is [\t\n\f\r ], \S its complement, \w [0-9A-Za-z_] and \b an ASCII word boundary
/// The ways a script turns the option on, see [`script_sets_ignore_scripts`].
static CONFIG_SET_IGNORE_SCRIPTS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?-u:\b)config[\t\n\f\r ]+set[\t\n\f\r ]+ignore[-_]scripts(?:[\t\n\f\r ]+|[\t\n\f\r ]*=[\t\n\f\r ]*)["']?(?:true|1)(?-u:\b)"#).unwrap()
});
/// The ways a script turns on `dangerouslyAllowAllBuilds` of aube.
static CONFIG_SET_ALLOW_ALL_BUILDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?-u:\b)config[\t\n\f\r ]+set[\t\n\f\r ]+(?:--?[0-9A-Za-z_-]+(?:=[^\t\n\f\r ]+)?[\t\n\f\r ]+)*dangerously[-_]?allow[-_]?all[-_]?builds(?:[\t\n\f\r ]+|[\t\n\f\r ]*=[\t\n\f\r ]*)["']?(?:true|1)(?-u:\b)"#).unwrap()
});
/// Only an `export` or a write to $GITHUB_ENV reaches a later command: `X=1 aube install` is the environment of that
/// command.
static ENV_ALLOW_ALL_BUILDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?im)(?:(?-u:\b)export[\t\n\f\r ]+(?:-[0-9A-Za-z_]+[\t\n\f\r ]+)*(?:aube|npm_config)_dangerously_allow_all_builds[\t\n\f\r ]*=[\t\n\f\r ]*["']?(?:true|1)(?-u:\b)|^.*(?-u:\b)(?:aube|npm_config)_dangerously_allow_all_builds[\t\n\f\r ]*=[\t\n\f\r ]*["']?(?:true|1)(?-u:\b).*>>[\t\n\f\r ]*["']?\$\{?GITHUB_ENV)"#).unwrap()
});
static ALLOW_ALL_BUILDS_SETTING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)dangerously[-_]?allow[-_]?all[-_]?builds[\t\n\f\r ]*=[\t\n\f\r ]*["']?(?:true|1)(?-u:\b)"#)
        .unwrap()
});
static AUBE_IGNORE_SCRIPTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^ignoreScripts:[\t\n\f\r ]*["']?true(?-u:\b)"#).unwrap());
static ENV_IGNORE_SCRIPTS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?-u:\b)npm_config_ignore_scripts[\t\n\f\r ]*=[\t\n\f\r ]*["']?(?:true|1)(?-u:\b)"#).unwrap()
});
static NPMRC_REDIRECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:>>?|(?-u:\b)tee(?-u:\b)(?:[\t\n\f\r ]+-a)?)[\t\n\f\r ]*["']?[^\t\n\f\r "'|;&]*\.npmrc(?-u:\b)"#)
        .unwrap()
});
static HEREDOC_START_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<<-?[\t\n\f\r ]*["']?([A-Za-z_][A-Za-z0-9_]*)["']?"#).unwrap());
static SETTING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)ignore[-_]scripts[\t\n\f\r ]*=[\t\n\f\r ]*["']?(?:true|1)(?-u:\b)"#).unwrap());
static BUNFIG_IGNORE_SCRIPTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[\t\n\f\r ]*ignoreScripts[\t\n\f\r ]*=[\t\n\f\r ]*true(?-u:\b)").unwrap());
static YARNRC_ENABLE_SCRIPTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^enableScripts:[\t\n\f\r ]*["']?([0-9A-Za-z_]+)"#).unwrap());
static SHELL_VAR_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());

impl RuleUnlockedInstall {
    pub(super) fn check_lifecycle_scripts(&mut self, step: &Step, a: &AnalyzedRun<'_>, c: &Command, inst: &Install) {
        if inst.ecosystem != "npm" || inst.run || inst.global || inst.no_scripts || !self.pedantic() {
            return;
        }
        match c.tool.as_str() {
            "npm" | "yarn" | "bun" => {}
            "aube" => {
                self.check_aube_builds(step, a, c, inst);
                return;
            }
            _ => return,
        }
        if !lifecycle_verb(inst) {
            return;
        }
        let s = &a.script;
        if self.scripts_disabled_by_workflow(step, &c.tool, &s.source[..c.loc.offset]) {
            return;
        }
        if ignore_scripts_in_command_env(s, c) {
            return;
        }
        let Some(dirs) = self.command_dirs(step, s, c) else { return };
        if self.scripts_disabled_by_repository(&dirs, &c.tool) {
            return;
        }
        let mut name = c.name.clone();
        if !inst.verb.is_empty() && !(c.tool == "yarn" && c.sub(0).is_empty()) {
            name = format!("{name} {}", inst.verb);
        }
        let q = quote(&name);
        let msg = match c.tool.as_str() {
            "npm" => format!(
                "{q} runs the lifecycle scripts (preinstall, install, postinstall) of every dependency, and a compromised release uses them to run code on the runner. pass `--ignore-scripts` or set `ignore-scripts=true` in .npmrc, and run what a package needs with `npm rebuild`"
            ),
            "yarn" => format!(
                "{q} runs the lifecycle scripts (preinstall, install, postinstall) of every dependency, and a compromised release uses them to run code on the runner. pass `--ignore-scripts` (`--mode=skip-build` in Yarn 2+) or set `enableScripts: false` in .yarnrc.yml"
            ),
            _ => format!(
                "{q} runs the lifecycle scripts of the packages on the default trusted list of bun, and a compromised release of one of them uses them to run code on the runner. pass `--ignore-scripts`, or list the packages that need them in \"trustedDependencies\" of package.json (a list replaces the default one)"
            ),
        };
        self.report(a, c, msg);
    }

    /// `scriptsDisabledByWorkflow`: the workflow itself turns the scripts off for the step: an environment variable,
    /// or a script of the job that sets the option. `before` is the part of the script of the step before the
    /// install.
    fn scripts_disabled_by_workflow(&self, step: &Step, tool: &str, before: &str) -> bool {
        let mut names = vec!["npm_config_ignore_scripts", "NPM_CONFIG_IGNORE_SCRIPTS"];
        match tool {
            "yarn" => names.push("YARN_ENABLE_SCRIPTS"),
            "aube" => names.push("AUBE_IGNORE_SCRIPTS"),
            _ => {}
        }
        for n in names {
            let Some(v) = self.ctx.env_value(step, n) else { continue };
            let val = go_to_lower_trim(&v.value);
            if n.starts_with("YARN_") {
                if val == "false" || val == "0" || v.contains_expression() {
                    return true;
                }
                continue;
            }
            if val == "true" || val == "1" || v.contains_expression() {
                return true;
            }
        }
        self.job_script_matches(step, before, script_sets_ignore_scripts)
    }

    /// `jobScriptMatches`: the script of an earlier step of the job matches, or the part of the script of the step
    /// itself that comes before the install: what a script does after the install does not change it.
    fn job_script_matches(&self, step: &Step, before: &str, matches: fn(&str) -> bool) -> bool {
        if self.job.is_none() {
            return false;
        }
        let (steps, found) = self.steps_before(step);
        if steps.iter().any(|st| st.run.as_deref().is_some_and(matches)) {
            return true;
        }
        found && matches(before)
    }

    /// `scriptsDisabledByRepository`: the files of the repository in the directories settle the scripts of the tool:
    /// they are off, or an allow list shows that someone decided.
    fn scripts_disabled_by_repository(&mut self, dirs: &[String], tool: &str) -> bool {
        for d in dirs {
            let rc = self.files.npmrc(d).unwrap_or_default();
            if rc.get("ignore-scripts").is_some_and(|v| go_equal_fold(v, "true")) {
                return true; // npm, and Yarn 1 and bun read it too
            }
            let pkg = self.files.package_json(d).unwrap_or_default();
            match tool {
                "npm" => {
                    if rc.contains_key("allow-scripts") || pkg.allow_scripts.is_some() {
                        return true;
                    }
                }
                "bun" => {
                    if pkg.trusted_dependencies.as_ref().is_some_and(|t| *t != Json::Null) {
                        return true;
                    }
                    if self.files.read(&go_join(d, "bunfig.toml")).is_some_and(|t| BUNFIG_IGNORE_SCRIPTS_RE.is_match(t))
                    {
                        return true;
                    }
                }
                "yarn" => {
                    if self.yarn_skips_scripts(d, &pkg) {
                        return true;
                    }
                }
                "aube" => {
                    if rc.get("ignoreScripts").is_some_and(|v| go_equal_fold(v, "true")) {
                        return true;
                    }
                    if self.aube_workspace_yaml(d).is_some_and(|t| AUBE_IGNORE_SCRIPTS_RE.is_match(&t)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// `yarnSkipsScripts`: Yarn does not run the scripts of dependencies in the directory.
    fn yarn_skips_scripts(&mut self, dir: &str, pkg: &PackageJson) -> bool {
        if let Some(text) = self.files.read(&go_join(dir, ".yarnrc.yml"))
            && let Some(m) = YARNRC_ENABLE_SCRIPTS_RE.captures(text)
        {
            return go_equal_fold(&m[1], "false");
        }
        // Yarn 2+ without the setting: the default is true up to Yarn 4.13 and false from 4.14 (Configuration.ts of
        // the release tags), so only a version that package.json names can tell; the same holds without .yarnrc.yml
        pkg.manager_version("yarn").is_some_and(|(major, minor)| major > 4 || (major == 4 && minor >= 14))
    }

    /// `aubeWorkspaceYAML`: the workspace file that aube reads in the directory: aube-workspace.yaml, and the
    /// pnpm-workspace.yaml only when there is none.
    pub(super) fn aube_workspace_yaml(&mut self, dir: &str) -> Option<String> {
        if let Some(t) = self.files.read(&go_join(dir, "aube-workspace.yaml")) {
            return Some(t.to_string());
        }
        self.files.read(&go_join(dir, "pnpm-workspace.yaml")).map(str::to_string)
    }

    /// `checkAubeBuilds`: `aube install` and `aube add` that run the build scripts of every dependency because the
    /// project opted out of the allow list of aube.
    fn check_aube_builds(&mut self, step: &Step, a: &AnalyzedRun<'_>, c: &Command, inst: &Install) {
        if !matches!(inst.verb.as_str(), "install" | "i" | "add" | "a") {
            return; // `aube ci` sets dangerouslyAllowAllBuilds to false itself, and `aube dlx` has --allow-build=PKG
        }
        let s = &a.script;
        let before = &s.source[..c.loc.offset];
        if self.scripts_disabled_by_workflow(step, &c.tool, before) || ignore_scripts_in_command_env(s, c) {
            return;
        }
        let Some(dirs) = self.command_dirs(step, s, c) else { return };
        if self.scripts_disabled_by_repository(&dirs, &c.tool) {
            return;
        }
        let Some(why) = self.aube_allows_every_build(step, s, c, before, &dirs) else { return };
        let name = format!("{} {}", c.name, inst.verb);
        self.report(a, c, format!("{} runs the lifecycle scripts of every dependency ({why}), and a compromised release uses them to run code on the runner. aube runs only the scripts that `allowBuilds` and its built-in list of trusted packages allow: remove this, review what was skipped with `aube ignored-builds` and approve the packages that need a build with `aube approve-builds`", quote(&name)));
    }

    /// `aubeAllowsEveryBuild`: how the install is told to run the build scripts of every dependency, `None` if it is
    /// not. Only a literal true counts: a value that is an expression is not known.
    fn aube_allows_every_build(
        &mut self,
        step: &Step,
        s: &Script,
        c: &Command,
        before: &str,
        dirs: &[String],
    ) -> Option<String> {
        // the command line beats every other place, and the last flag wins
        if let Some(f) = last_flag(c, "--dangerously-allow-all-builds") {
            return match &f.value {
                None => Some("`--dangerously-allow-all-builds`".to_string()),
                Some(v) if !v.dynamic() && age_setting_on(&v.value) => {
                    Some("`--dangerously-allow-all-builds`".to_string())
                }
                _ => None,
            };
        }
        let is_true = |v: &str| {
            let v = v.trim_matches(go_space);
            go_equal_fold(v, "true") || v == "1"
        };
        for &i in &c.assigns {
            let a = &s.assignments[i];
            if (go_equal_fold(&a.name, "aube_dangerously_allow_all_builds")
                || go_equal_fold(&a.name, "npm_config_dangerously_allow_all_builds"))
                && a.value.as_ref().is_some_and(|v| !v.dynamic() && is_true(&v.value))
            {
                return Some(format!("`{}` is true", a.name));
            }
        }
        for n in [
            "AUBE_DANGEROUSLY_ALLOW_ALL_BUILDS",
            "npm_config_dangerously_allow_all_builds",
            "NPM_CONFIG_DANGEROUSLY_ALLOW_ALL_BUILDS",
        ] {
            if let Some(v) = self.ctx.env_value(step, n)
                && !v.contains_expression()
                && is_true(&v.value)
            {
                return Some(format!("`{n}` is true"));
            }
        }
        if self.job_script_matches(step, before, script_allows_every_build) {
            return Some("an earlier script sets `dangerouslyAllowAllBuilds`".to_string());
        }
        for d in dirs {
            let rc = self.files.npmrc(d).unwrap_or_default();
            for k in ["dangerouslyAllowAllBuilds", "dangerously-allow-all-builds"] {
                if rc.get(k).is_some_and(|v| is_true(v)) {
                    return Some(format!("`{k}=true` in .npmrc"));
                }
            }
            if self.aube_workspace_yaml(d).is_some_and(|t| allow_builds_has_wildcard(&t)) {
                return Some("`allowBuilds` has the entry `\"*\": true`".to_string());
            }
            if self.files.package_json(d).unwrap_or_default().allows_every_build() {
                return Some("`allowBuilds` in package.json has the entry `\"*\": true`".to_string());
            }
        }
        None
    }
}

/// `strings.ToLower(strings.TrimSpace(v))`.
fn go_to_lower_trim(v: &str) -> String {
    jactionlint_core::gofmt::go_to_lower(v.trim_matches(go_space))
}

/// `ignoreScriptsInCommandEnv`: the environment of the command itself turns the scripts off:
/// `npm_config_ignore_scripts=true npm ci`, and the wrappers that take assignments as arguments (`env
/// npm_config_ignore_scripts=true npm ci`, `sudo -E npm_config_ignore_scripts=true npm ci`), which the parser does
/// not list as assignments of the command.
fn ignore_scripts_in_command_env(s: &Script, c: &Command) -> bool {
    // a word is dynamic when it has an expansion; the words made of the text after `=` have only their raw text
    let on = |name: &str, value: &str, dynamic: bool| {
        (go_equal_fold(name, "npm_config_ignore_scripts")
            || (c.tool == "aube" && go_equal_fold(name, "aube_ignore_scripts")))
            && (dynamic || go_equal_fold(value, "true") || value == "1")
    };
    for &i in &c.assigns {
        let a = &s.assignments[i];
        if let Some(v) = &a.value
            && on(&a.name, &v.value, v.dynamic())
        {
            return true;
        }
    }
    for w in &c.words {
        if c.is_name_word(w) {
            break;
        }
        if let Some((name, value)) = w.value.split_once('=')
            && SHELL_VAR_NAME_RE.is_match(name)
        {
            let raw = &w.raw.as_bytes()[(name.len() + 1).min(w.raw.len())..];
            if on(name, value, raw.contains(&b'$')) {
                return true;
            }
        }
    }
    false
}

/// `lifecycleVerb`: the command installs packages (which runs their scripts) and does not only look at them.
pub(super) fn lifecycle_verb(inst: &Install) -> bool {
    matches!(
        inst.verb.as_str(),
        "install"
            | "i"
            | "add"
            | "ci"
            | "in"
            | "ins"
            | "inst"
            | "insta"
            | "instal"
            | "isnt"
            | "isnta"
            | "isntal"
            | "isntall"
            | "clean-install"
            | "cit"
            | "clean-install-test"
            | "install-ci-test"
            | "a"
    )
}

/// The line of the text around a match of [`NPMRC_REDIRECT_RE`] at `start`, and the text after it.
fn line_at(text: &str, start: usize) -> (&str, &str) {
    let start = line_start_of(text, start);
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    (&text[start..end], &text[(end + 1).min(text.len())..])
}

/// The setting is written into a .npmrc by a command of the text: on the line of the redirect (`echo
/// ignore-scripts=true >> .npmrc`) or in the heredoc of that command, and nowhere else.
fn written_to_npmrc(text: &str, setting: &Regex) -> bool {
    for m in NPMRC_REDIRECT_RE.find_iter(text) {
        let (line, rest) = line_at(text, m.start());
        if setting.is_match(line) {
            return true;
        }
        if let Some(h) = HEREDOC_START_RE.captures(line)
            && setting.is_match(&heredoc_body(rest, &h[1]))
        {
            return true;
        }
    }
    false
}

/// `scriptSetsIgnoreScripts`: the script turns the option on in the configuration that a later install reads: `npm
/// config set ignore-scripts true`, the environment variable `npm_config_ignore_scripts=true`, or
/// `ignore-scripts=true` written to a .npmrc. Text that only prints the setting does not.
fn script_sets_ignore_scripts(text: &str) -> bool {
    if CONFIG_SET_IGNORE_SCRIPTS_RE.is_match(text) || ENV_IGNORE_SCRIPTS_RE.is_match(text) {
        return true;
    }
    if !jactionlint_core::gofmt::go_to_lower(text).contains("ignore") {
        return false;
    }
    written_to_npmrc(text, &SETTING_RE)
}

/// `heredocBody`: the lines of a heredoc, from the start of the text up to the line that is the delimiter.
fn heredoc_body(text: &str, delim: &str) -> String {
    let mut body = String::new();
    for l in text.split('\n') {
        if l.trim_matches(go_space) == delim {
            break;
        }
        body.push_str(l);
        body.push('\n');
    }
    body
}

/// `lineStartOf`.
fn line_start_of(text: &str, i: usize) -> usize {
    text[..i].rfind('\n').map_or(0, |j| j + 1)
}

/// `scriptAllowsEveryBuild`: the script turns `dangerouslyAllowAllBuilds` on in the configuration that a later
/// install reads, the way [`script_sets_ignore_scripts`] does for `ignore-scripts`.
fn script_allows_every_build(text: &str) -> bool {
    if CONFIG_SET_ALLOW_ALL_BUILDS_RE.is_match(text) || ENV_ALLOW_ALL_BUILDS_RE.is_match(text) {
        return true;
    }
    if !jactionlint_core::gofmt::go_to_lower(text).contains("dangerously") {
        return false;
    }
    written_to_npmrc(text, &ALLOW_ALL_BUILDS_SETTING_RE)
}

/// `allowBuildsHasWildcard`: the `allowBuilds` map of a workspace file has the entry `"*": true`, written as a block
/// or as a flow mapping. Only the key `*` alone is the catch-all: `"@babel/*": true` allows one scope.
fn allow_builds_has_wildcard(text: &str) -> bool {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut inside = false;
    for (i, line) in lines.iter().enumerate() {
        let t = strip_yaml_comment(line).trim_matches(go_space);
        if let Some(rest) = line.strip_prefix("allowBuilds:") {
            let rest = strip_yaml_comment(rest).trim_matches(go_space);
            inside = rest.is_empty();
            if let Some(first) = rest.strip_prefix('{') {
                // a flow mapping, on this line or going on over the next ones until its closing brace
                let mut body = first.to_string();
                let mut k = i + 1;
                while !body.contains('}') && k < lines.len() && k < i + 50 {
                    body.push(' ');
                    body.push_str(strip_yaml_comment(lines[k]));
                    k += 1;
                }
                let body = body.split_once('}').map_or(body.as_str(), |(b, _)| b);
                for entry in body.split(',') {
                    if let Some((key, value)) = entry.split_once(':')
                        && is_allow_everything(key, value)
                    {
                        return true;
                    }
                }
            }
        } else if t.is_empty() {
        } else if !line.starts_with([' ', '\t']) {
            inside = false;
        } else if inside
            && let Some((key, value)) = t.split_once(':')
            && is_allow_everything(key, value)
        {
            return true;
        }
    }
    false
}

/// `isAllowEverything`: an entry of `allowBuilds` is `*: true`, with the key and the value quoted or not.
fn is_allow_everything(key: &str, value: &str) -> bool {
    let unquote = |v: &str| v.trim_matches(go_space).trim_matches(['"', '\'']).to_string();
    unquote(key) == "*" && go_equal_fold(&unquote(value), "true")
}

/// `stripYAMLComment`: removes a trailing comment from a line of YAML: a `#` at the start or after white space,
/// outside quotes.
fn strip_yaml_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let mut quote = 0u8;
    for i in 0..b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'#' && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t') {
            return &line[..i];
        }
    }
    line
}

/// `lastFlag`: the last flag of the command with the name.
fn last_flag<'c>(c: &'c Command, name: &str) -> Option<&'c Flag> {
    c.flags.iter().rev().find(|f| f.name == name)
}
