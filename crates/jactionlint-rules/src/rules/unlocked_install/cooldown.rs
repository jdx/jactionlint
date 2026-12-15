//! The port of rule_unlocked_install_cooldown.go: the pedantic finding of unlocked-install about the release age. An
//! install that resolves versions (it names packages, or reads a manifest without a lock file) takes the newest
//! release of every dependency, however new; a cooldown (only versions that are some days old) keeps compromised
//! releases out of the workflow. It is the counterpart of dependabot-cooldown for the installs of a `run:` script.
//!
//! The state of the release age at the install is decided by the places that set it, from the weakest to the
//! strongest, and the LAST assignment of a place wins over what came before (see [`AgeState`]):
//!
//! the default of the version of the tool < the files of the repository (root, then the working directory) < the
//! environment of the workflow < of the job < of the step < the scripts that ran before the install < the options of
//! the install command itself
//!
//! Every value goes through one function, [`age_setting_on`]. The install is reported when the final state is "not
//! set" or "off".

use std::collections::HashMap;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_atoi, go_to_lower};
use jactionlint_shell::runscript::{Command, Install};
use jactionlint_workflow::ast::{Env, Step, go_space};
use regex::Regex;

use super::RuleUnlockedInstall;
use super::scripts::lifecycle_verb;
use crate::rules::repo_files::go_join;
use crate::support::helpers::quote;
use crate::support::run_context::AnalyzedRun;

// Go's \s is [\t\n\f\r ] and \d is [0-9]
static PNPM_WORKSPACE_AGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^minimumReleaseAge:[\t\n\f\r ]*["']?([^"'\t\n\f\r #]+)"#).unwrap());
static BUNFIG_AGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[\t\n\f\r ]*minimumReleaseAge[\t\n\f\r ]*=[\t\n\f\r ]*["']?([^"'\t\n\f\r #]+)"#).unwrap()
});
static YARNRC_GATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^npmMinimalAgeGate:[\t\n\f\r ]*["']?([^"'\t\n\f\r #]+)"#).unwrap());
static PNPM_VERSION_TEXT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"pnpm@\^?([0-9]+)").unwrap());
pub(super) static TOML_HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\t\n\f\r ]*\[+[\t\n\f\r ]*([^\]]*?)[\t\n\f\r ]*\]+").unwrap());
static TOML_EXCLUDE_NEWER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\t\n\f\r ]*exclude-newer[\t\n\f\r ]*=[\t\n\f\r ]*(.+?)[\t\n\f\r ]*(#.*)?$").unwrap()
});
static ISO_ZERO_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^p(?:0+[ymwd])*(?:t(?:0+[hms])+)?$").unwrap());
static NUM_ZERO_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^0+(?:\.0+)?(?:[\t\n\f\r ]*[a-z]+)?$").unwrap());

/// `ageSettingOn`: the value of a release-age setting turns the age on. Off is no value, `false`, `none`, `off`,
/// `null`, `no`, a zero with or without a unit (`0`, `0d`, `0 days`) and a zero ISO 8601 duration (`P0D`, `PT0S`);
/// everything else is on, a variable or an expression included, because the author chose a value that is not known
/// here.
pub(super) fn age_setting_on(v: &str) -> bool {
    let v = go_to_lower(v.trim_matches(go_space).trim_matches(['"', '\'']).trim_matches(go_space));
    match v.as_str() {
        "" | "false" | "none" | "off" | "null" | "no" => return false,
        "p" => return true,
        _ => {}
    }
    !ISO_ZERO_RE.is_match(&v) && !NUM_ZERO_RE.is_match(&v)
}

/// `ageAssignment`: one place gives the key a value.
#[derive(Debug, Clone)]
struct AgeAssignment {
    key: &'static str,
    value: String,
}

/// `ageState`: what is known about the release age while the places are applied one after the other.
#[derive(Debug, Clone, Copy, Default)]
struct AgeState {
    set: bool,
    on: bool,
}

impl AgeState {
    /// `after`: applies the assignments of one place, which are in source order: the last one of each key wins, and
    /// the age is on when any key is on.
    fn after(self, assigns: &[AgeAssignment]) -> AgeState {
        if assigns.is_empty() {
            return self;
        }
        let mut last: HashMap<&str, &str> = HashMap::new();
        for a in assigns {
            last.insert(a.key, &a.value);
        }
        AgeState { set: true, on: last.values().any(|v| age_setting_on(v)) }
    }
}

/// `settingValue`: the pattern of a setting written in a script or an option: the name, a separator (`=`, `:` or
/// white space) and the value, which is the one capture group.
fn setting_value(name: &str) -> Regex {
    Regex::new(&format!(r#"(?i)(?:{name})[\t\n\f\r ]*(?:=|:|[\t\n\f\r ])[\t\n\f\r ]*["']?([^\t\n\f\r "']*)"#)).unwrap()
}

/// `ageTool`: how a tool is given a release age by the options of the command, the text of a script and the
/// environment. Each tool reads its own.
struct AgeTool {
    /// The key that an option of the command sets.
    flag_key: fn(&str) -> Option<&'static str>,
    /// The ways to write the settings in a script, or in the value of an option.
    texts: Vec<(&'static str, Regex)>,
    /// The key that an environment variable (lower case name) sets.
    env_key: fn(&str) -> Option<&'static str>,
}

static AGE_TOOLS: LazyLock<HashMap<&'static str, AgeTool>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    m.insert(
        "uv",
        AgeTool {
            flag_key: |n| (n == "--exclude-newer").then_some("exclude-newer"),
            texts: vec![("exclude-newer", setting_value(r"exclude[-_]newer"))],
            env_key: |n| (n == "uv_exclude_newer").then_some("exclude-newer"),
        },
    );
    m.insert(
        "pip",
        AgeTool {
            flag_key: |n| (n == "--uploaded-prior-to").then_some("uploaded-prior-to"),
            texts: vec![("uploaded-prior-to", setting_value(r"uploaded[-_]prior[-_]to"))],
            env_key: |n| (n == "pip_uploaded_prior_to").then_some("uploaded-prior-to"),
        },
    );
    m.insert(
        "npm",
        AgeTool {
            flag_key: |n| match n {
                "--min-release-age" => Some("min-release-age"),
                "--before" => Some("before"),
                _ => None,
            },
            texts: vec![
                ("min-release-age", setting_value(r"(?:npm_config_)?min[-_]release[-_]age")),
                ("before", setting_value(r"npm_config_before")),
                ("before", setting_value(r"config[\t\n\f\r ]+set[\t\n\f\r ]+before")),
            ],
            env_key: |n| match n {
                "npm_config_min_release_age" => Some("min-release-age"),
                "npm_config_before" => Some("before"),
                _ => None,
            },
        },
    );
    // pnpm reads minimum-release-age (not the min-release-age and before of npm) from the environment,
    // pnpm-workspace.yaml and, up to pnpm 10, .npmrc; minimumReleaseAgeExclude and minimumReleaseAgeStrict are other
    // settings
    m.insert(
        "pnpm",
        AgeTool {
            flag_key: |n| {
                let n = go_to_lower(n);
                (n == "--config.minimumreleaseage" || n == "--config.minimum-release-age")
                    .then_some("minimum-release-age")
            },
            texts: vec![("minimum-release-age", setting_value(r"minimum(?:-release-age|ReleaseAge|_release_age)"))],
            env_key: |n| {
                matches!(n, "npm_config_minimum_release_age" | "pnpm_config_minimum_release_age")
                    .then_some("minimum-release-age")
            },
        },
    );
    m.insert(
        "yarn",
        AgeTool {
            flag_key: |_| None,
            texts: vec![("npmMinimalAgeGate", setting_value(r"npmMinimalAgeGate|npm_minimal_age_gate"))],
            env_key: |n| (n == "yarn_npm_minimal_age_gate").then_some("npmMinimalAgeGate"),
        },
    );
    // bun: --minimum-release-age (seconds) and [install] minimumReleaseAge of bunfig.toml, nothing in .npmrc
    m.insert(
        "bun",
        AgeTool {
            flag_key: |n| (n == "--minimum-release-age").then_some("minimumReleaseAge"),
            texts: vec![("minimumReleaseAge", setting_value(r"minimumReleaseAge|minimum-release-age"))],
            env_key: |_| None,
        },
    );
    // aube has no option for it. `aube config set minimumReleaseAge 0` and `AUBE_MINIMUM_RELEASE_AGE=0` in a script
    // are read by the text patterns, the environment of the workflow by env_key
    m.insert(
        "aube",
        AgeTool {
            flag_key: |_| None,
            texts: vec![("minimum-release-age", setting_value(r"minimum(?:-release-age|ReleaseAge|_release_age)"))],
            env_key: |n| {
                matches!(n, "npm_config_minimum_release_age" | "aube_minimum_release_age")
                    .then_some("minimum-release-age")
            },
        },
    );
    m
});

/// The entry of a tool which no setting reaches (the zero value of `ageTool` in Go).
static NO_AGE_TOOL: LazyLock<AgeTool> =
    LazyLock::new(|| AgeTool { flag_key: |_| None, texts: Vec::new(), env_key: |_| None });

/// `ageToolOf`: the entry of [`AGE_TOOLS`] of the tool of a command.
fn age_tool_of(tool: &str) -> &'static AgeTool {
    let tool = match tool {
        "uvx" => "uv",
        "pipx" => "pip",
        t => t,
    };
    AGE_TOOLS.get(tool).unwrap_or(&NO_AGE_TOOL)
}

impl AgeTool {
    /// `textAssignments`: the settings that the text writes, in the order of the text.
    fn text_assignments(&self, text: &str) -> Vec<AgeAssignment> {
        let mut all: Vec<(usize, AgeAssignment)> = Vec::new();
        for (key, re) in &self.texts {
            for m in re.captures_iter(text) {
                let v = m.get(1).map_or("", |g| g.as_str());
                all.push((m.get(0).unwrap().start(), AgeAssignment { key, value: v.to_string() }));
            }
        }
        all.sort_by_key(|(p, _)| *p); // stable, as sort.SliceStable
        all.into_iter().map(|(_, a)| a).collect()
    }

    /// `flagAssignments`: what the options of the command set, in order: the options of the tool, and a setting
    /// inside the value of any option.
    fn flag_assignments(&self, c: &Command) -> Vec<AgeAssignment> {
        let mut out = Vec::new();
        for f in &c.flags {
            if let Some(key) = (self.flag_key)(&f.name) {
                // an option without a value of its own is taken as set
                let value = f.value.as_ref().map_or_else(|| "set".to_string(), |v| v.value.clone());
                out.push(AgeAssignment { key, value });
            }
            if let Some(v) = &f.value {
                out.extend(self.text_assignments(&v.value));
            }
        }
        out
    }

    /// `envAssignments`: what the environment variables of one scope set, by the order of their names.
    fn env_assignments(&self, env: Option<&Env>) -> Vec<AgeAssignment> {
        let Some(vars) = env.and_then(|e| e.vars.as_ref()) else { return Vec::new() };
        let mut names: Vec<&String> = vars.keys().collect();
        names.sort();
        let mut out = Vec::new();
        for name in names {
            if let Some(key) = (self.env_key)(name) {
                out.push(AgeAssignment { key, value: vars[name].value.value.clone() });
            }
        }
        out
    }
}

/// `lockFilesOf`: the lock files of the package managers of npm.
fn lock_files_of(tool: &str) -> &'static [&'static str] {
    match tool {
        "npm" => &["package-lock.json", "npm-shrinkwrap.json"],
        "yarn" => &["yarn.lock"],
        "pnpm" => &["pnpm-lock.yaml"],
        "bun" => &["bun.lock", "bun.lockb"],
        // aube reads and writes the lock file the project has, see https://aube.sh/package-manager/lockfiles
        "aube" => {
            &["aube-lock.yaml", "pnpm-lock.yaml", "bun.lock", "yarn.lock", "npm-shrinkwrap.json", "package-lock.json"]
        }
        _ => &[],
    }
}

/// `pnpmNpmrcMode`: what the `minimum-release-age` of a .npmrc means for pnpm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PnpmNpmrcMode {
    /// The version of pnpm does not read the key from .npmrc (11 and later read only pnpm-workspace.yaml and their
    /// config file; before 10.16 there is no such setting).
    Ignored,
    /// pnpm 10.16 up to 11 read it.
    Read,
    /// The version is not known, so a value that turns the age on is believed and one that turns it off is not.
    Unknown,
}

const WHY: &str = "takes the newest release of every dependency, however new, so a compromised release reaches the workflow before it is found and pulled. ";

impl RuleUnlockedInstall {
    pub(super) fn check_release_age(&mut self, step: &Step, a: &AnalyzedRun<'_>, c: &Command, inst: &Install) {
        if !self.pedantic() || inst.locked {
            return;
        }
        match inst.ecosystem {
            "pypi" => {
                if !matches!(c.tool.as_str(), "pip" | "uv" | "uvx" | "pipx") {
                    return;
                }
                if inst.from_manifest || c.has_flag(&["-c", "--constraint"]) {
                    return;
                }
            }
            "npm" => {
                match c.tool.as_str() {
                    "npm" | "pnpm" | "yarn" | "bun" => {}
                    // `aube ci` is a frozen install (inst.locked), and `aube install` takes no package
                    "aube" if aube_resolves(inst) => {}
                    _ => return,
                }
                if inst.run || !lifecycle_verb(inst) {
                    return;
                }
            }
            _ => return,
        }
        // these point uv at another configuration, which is not known; `--no-config` is the opposite and is handled
        // where the files are read
        if c.has_flag(&["--project", "--directory", "--config-file"]) && c.tool == "uv" {
            return;
        }
        let s = &a.script;
        let Some(dirs) = self.command_dirs(step, s, c) else { return };
        if inst.ecosystem == "npm"
            && inst.from_manifest
            && !told_not_to_freeze(c)
            && (self.root.is_empty() || self.has_any_file(&dirs, lock_files_of(&c.tool)))
        {
            // nothing is resolved when the lock file decides the versions, and without the repository it is not
            // known whether there is one
            return;
        }
        let before = &s.source[..c.loc.offset];
        let st = self.release_age_at(&dirs, step, c, before);
        if st.set && st.on {
            return;
        }
        let mut name = c.name.clone();
        match c.tool.as_str() {
            "uv" => {
                name = "uv".to_string();
                let p = c.sub(0);
                if !p.is_empty() {
                    name = format!("{name} {p}");
                    if c.sub(1) == "install" || c.sub(1) == "run" {
                        name = format!("{name} {}", c.sub(1));
                    }
                }
            }
            "uvx" => {}
            "pip" => {
                if !c.name.starts_with("pip") {
                    name = "python -m pip".to_string();
                }
                name = format!("{name} {}", inst.verb);
            }
            _ => {
                if !inst.verb.is_empty() && !(c.tool == "yarn" && c.sub(0).is_empty()) {
                    name = format!("{name} {}", inst.verb);
                }
            }
        }
        let q = quote(&name);
        let msg = match c.tool.as_str() {
            "uv" | "uvx" => format!(
                "{q} {WHY}pass `--exclude-newer` with a duration (`--exclude-newer \"7 days\"`) or a date, or set `exclude-newer` in uv.toml"
            ),
            "pip" | "pipx" => format!(
                "{q} {WHY}pass `--uploaded-prior-to` (pip 26.0 and later; a date, or a duration such as `P7D`), or install with uv and `--exclude-newer`"
            ),
            "npm" => format!(
                "{q} {WHY}pass `--min-release-age=7` or set `min-release-age=7` in .npmrc (npm 11.10 and later)"
            ),
            "aube" => format!(
                "{q} {WHY}aube waits one day for a release by default (`minimumReleaseAge` of 1440 minutes), but the settings of this install turn that off. set `minimumReleaseAge` (in minutes) to more than 0 in aube-workspace.yaml, or remove the setting that makes it 0"
            ),
            "pnpm" => {
                format!("{q} {WHY}set `minimumReleaseAge` (in minutes, pnpm 10.16 and later) in pnpm-workspace.yaml")
            }
            "yarn" => format!(
                "{q} {WHY}set `npmMinimalAgeGate` in .yarnrc.yml (Yarn 4.10 and later, Yarn 1 has no such setting)"
            ),
            _ => format!(
                "{q} {WHY}set `minimumReleaseAge` (in seconds, bun 1.3 and later) under `[install]` in bunfig.toml"
            ),
        };
        self.report(a, c, msg);
    }

    /// `releaseAgeAt`: the state of the release age for the install: the places in the order of the comment of this
    /// module, the last assignment winning. `before` is the part of the script of the step before the install.
    fn release_age_at(&mut self, dirs: &[String], step: &Step, c: &Command, before: &str) -> AgeState {
        let tool = age_tool_of(&c.tool);
        let mut st = AgeState::default();
        // the default of the version of the tool, and the files
        if self.age_default_on(dirs, step, c, before) {
            st = AgeState { set: true, on: true };
        }
        let mode = if c.tool == "pnpm" { self.pnpm_npmrc_mode(dirs, step, before) } else { PnpmNpmrcMode::Ignored };
        for d in dirs {
            for assigns in self.age_files(d, c, mode) {
                st = st.after(&assigns);
            }
        }
        // the environment, from the workflow to the step
        for env in [self.ctx.workflow_env(), self.ctx.job_env(), step.env.as_ref()] {
            st = st.after(&tool.env_assignments(env));
        }
        // the scripts that ran before the install
        let mut scripts = String::new();
        for sp in self.steps_before(step).0 {
            if let Some(r) = &sp.run {
                scripts.push_str(r);
                scripts.push('\n');
            }
        }
        scripts.push_str(before);
        st = st.after(&tool.text_assignments(&scripts));
        // the options of the command
        st.after(&tool.flag_assignments(c))
    }

    /// `ageDefaultOn`: the version of the tool waits for a release by default: pnpm 11 (one day), Yarn 4.15 (one day)
    /// and aube (one day, in every version). A Yarn 2+ project of a version that is not known is taken as such too.
    fn age_default_on(&mut self, dirs: &[String], step: &Step, c: &Command, before: &str) -> bool {
        match c.tool.as_str() {
            "aube" => return true,
            "pnpm" => {
                if self.pnpm_version_in_job(step, before) >= 11 {
                    return true;
                }
                for d in dirs {
                    let pkg = self.files.package_json(d).unwrap_or_default();
                    if pkg.manager_version("pnpm").is_some_and(|(major, _)| major >= 11) {
                        return true;
                    }
                }
            }
            "yarn" => {
                for d in dirs {
                    let pkg = self.files.package_json(d).unwrap_or_default();
                    let has_rc = self.files.read(&go_join(d, ".yarnrc.yml")).is_some();
                    if let Some((major, minor)) = pkg.manager_version("yarn") {
                        if major > 4 || (major == 4 && minor >= 15) {
                            return true;
                        }
                    } else if has_rc {
                        return true;
                    }
                }
            }
            _ => {}
        }
        false
    }

    /// `pnpmNpmrcMode`: the mode from the version of pnpm that package.json (packageManager) or the job
    /// (pnpm/action-setup, pnpm@N in a script) names.
    fn pnpm_npmrc_mode(&mut self, dirs: &[String], step: &Step, before: &str) -> PnpmNpmrcMode {
        let mut version = None;
        for d in dirs {
            if let Some(v) = self.files.package_json(d).unwrap_or_default().manager_version("pnpm") {
                version = Some(v);
            }
        }
        if version.is_none() {
            let major = self.pnpm_version_in_job(step, before);
            if major > 0 {
                // only the major version is named: 10 is taken as one that has the setting
                version = Some((major, 16));
            }
        }
        match version {
            None => PnpmNpmrcMode::Unknown,
            Some((10, minor)) if minor >= 16 => PnpmNpmrcMode::Read,
            Some(_) => PnpmNpmrcMode::Ignored,
        }
    }

    /// `ageFiles`: the assignments of the files of the directory that the tool reads, one list for each file, the
    /// weakest first.
    fn age_files(&mut self, dir: &str, c: &Command, mode: PnpmNpmrcMode) -> Vec<Vec<AgeAssignment>> {
        let mut out = Vec::new();
        let all = |re: &Regex, key: &'static str, text: &str| -> Vec<AgeAssignment> {
            re.captures_iter(text).map(|m| AgeAssignment { key, value: m[1].to_string() }).collect()
        };
        match c.tool.as_str() {
            "uv" | "uvx" => {
                if c.has_flag(&["--no-config"]) {
                    // uv reads no uv.toml and no pyproject.toml
                    return Vec::new();
                }
                if let Some(text) = self.files.read(&go_join(dir, "pyproject.toml")) {
                    out.push(uv_assignments(text, &["tool.uv", "tool.uv.pip"]));
                }
                if let Some(text) = self.files.read(&go_join(dir, "uv.toml")) {
                    out.push(uv_assignments(text, &["", "pip"]));
                }
            }
            "npm" => {
                let rc = self.files.npmrc(dir).unwrap_or_default();
                let mut assigns = Vec::new();
                for k in ["min-release-age", "before"] {
                    if let Some(v) = rc.get(k) {
                        assigns.push(AgeAssignment { key: k, value: v.clone() });
                    }
                }
                out.push(assigns);
            }
            "pnpm" => {
                // up to pnpm 10 .npmrc, in this spelling; pnpm-workspace.yaml wins
                if let Some(v) = self.files.npmrc(dir).unwrap_or_default().get("minimum-release-age")
                    && (mode == PnpmNpmrcMode::Read || (mode == PnpmNpmrcMode::Unknown && age_setting_on(v)))
                {
                    out.push(vec![AgeAssignment { key: "minimum-release-age", value: v.clone() }]);
                }
                if let Some(text) = self.files.read(&go_join(dir, "pnpm-workspace.yaml")) {
                    out.push(all(&PNPM_WORKSPACE_AGE_RE, "minimum-release-age", text));
                }
            }
            "aube" => {
                // .npmrc (both spellings of the key), then the workspace file, which wins: aube-workspace.yaml, and
                // the pnpm-workspace.yaml only when there is none
                let rc = self.files.npmrc(dir).unwrap_or_default();
                let mut assigns = Vec::new();
                for k in ["minimum-release-age", "minimumReleaseAge"] {
                    if let Some(v) = rc.get(k) {
                        assigns.push(AgeAssignment { key: "minimum-release-age", value: v.clone() });
                    }
                }
                out.push(assigns);
                if let Some(text) = self.aube_workspace_yaml(dir) {
                    out.push(all(&PNPM_WORKSPACE_AGE_RE, "minimum-release-age", &text));
                }
            }
            "yarn" => {
                if let Some(text) = self.files.read(&go_join(dir, ".yarnrc.yml")) {
                    out.push(all(&YARNRC_GATE_RE, "npmMinimalAgeGate", text));
                }
            }
            "bun" => {
                // bunfig.toml only, and only its [install] table
                if let Some(text) = self.files.read(&go_join(dir, "bunfig.toml")) {
                    let mut assigns = Vec::new();
                    let mut table = String::new();
                    for line in text.split('\n') {
                        if let Some(m) = TOML_HEADER_RE.captures(line) {
                            table = m[1].to_string();
                        } else if let Some(m) = BUNFIG_AGE_RE.captures(line)
                            && table == "install"
                        {
                            assigns.push(AgeAssignment { key: "minimumReleaseAge", value: m[1].replace('_', "") });
                        }
                    }
                    out.push(assigns);
                }
            }
            _ => {}
        }
        out
    }

    fn has_any_file(&mut self, dirs: &[String], names: &[&str]) -> bool {
        for d in dirs {
            for n in names {
                if self.files.read(&go_join(d, n)).is_some() {
                    return true;
                }
            }
        }
        false
    }

    /// `pnpmVersionInJob`: the major version of pnpm that the job names: `pnpm/action-setup` with a version, or a
    /// script that installs `pnpm@11`. 0 when none does. For the step itself only the script before the install
    /// counts.
    fn pnpm_version_in_job(&self, step: &Step, before: &str) -> i64 {
        if self.job.is_none() {
            return 0;
        }
        let versions_in = |text: &str, best: &mut i64| {
            for m in PNPM_VERSION_TEXT_RE.captures_iter(text) {
                if let Ok(n) = go_atoi(&m[1])
                    && n > *best
                {
                    *best = n;
                }
            }
        };
        let mut best = 0;
        let (steps, found) = self.steps_before(step);
        for st in steps {
            if let Some(v) = &st.pnpm_setup_version {
                let v = v.trim_matches(go_space).trim_start_matches(['^', '~', 'v']);
                let major = v.split_once('.').map_or(v, |(m, _)| m);
                if let Ok(n) = go_atoi(major)
                    && n > best
                {
                    best = n;
                }
            }
            if let Some(r) = &st.run {
                versions_in(r, &mut best);
            }
        }
        if found {
            versions_in(before, &mut best);
        }
        best
    }
}

/// `uvAssignments`: the exclude-newer keys of the given tables of a TOML file ("" is the top level).
fn uv_assignments(text: &str, tables: &[&str]) -> Vec<AgeAssignment> {
    let mut out = Vec::new();
    let mut table = String::new();
    for line in text.split('\n') {
        if let Some(m) = TOML_HEADER_RE.captures(line) {
            table = m[1].to_string();
        } else if let Some(m) = TOML_EXCLUDE_NEWER_RE.captures(line) {
            for t in tables {
                if table == *t {
                    out.push(AgeAssignment {
                        key: "exclude-newer",
                        value: m[1].trim_matches(['"', '\'', ' ']).to_string(),
                    });
                }
            }
        }
    }
    out
}

/// `toldNotToFreeze`: the command switches the freeze of the lock file off (`--no-frozen-lockfile`,
/// `--frozen-lockfile=false`): it then resolves the versions again although the repository has the lock file.
fn told_not_to_freeze(c: &Command) -> bool {
    if c.has_flag(&["--no-frozen-lockfile"]) {
        return true;
    }
    // aube freezes by default in CI. These two resolve again, the whole lock file or the entries that drifted
    if c.tool == "aube" && c.has_flag(&["--prefer-frozen-lockfile", "--fix-lockfile"]) {
        return true;
    }
    c.flags.iter().any(|f| {
        matches!(f.name.as_str(), "--frozen-lockfile" | "--immutable" | "--ci")
            && f.value.as_ref().is_some_and(|v| !v.dynamic() && !age_setting_on(&v.value))
    })
}

/// `aubeResolves`: the aube command resolves versions: `aube install` and `aube add` (`aube ci` and `aube dlx` are
/// not installs of the project, and the first is frozen).
fn aube_resolves(inst: &Install) -> bool {
    matches!(inst.verb.as_str(), "install" | "i" | "add" | "a")
}
