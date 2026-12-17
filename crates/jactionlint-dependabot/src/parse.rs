//! The parser of Dependabot configurations (dependabot_parse.go). It reads the YAML node tree with the helpers of the
//! parser of workflows, so that the messages of the syntax errors are the same, and reports the errors with the ID
//! "dependabot-syntax".

use std::collections::{HashMap, HashSet};

use jactionlint_config::rules::edit_distance;
use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote, go_to_lower, quotes};
use jactionlint_workflow::ast::{Bool, Int, Pos, Str};
use jactionlint_workflow::parse::{Entry, Parser, SYNTAX_CHECK_KIND, pos_at};
use jactionlint_yaml::{self as yaml, Kind, Node};

use crate::ast::*;

/// The ID of the syntax errors of the Dependabot configuration (`dependabotSyntaxID`).
pub const DEPENDABOT_SYNTAX_ID: &str = "dependabot-syntax";

/// The largest number of days that Dependabot accepts in a cooldown (`dependabotMaxCooldownDays`).
pub const MAX_COOLDOWN_DAYS: i64 = 90;

// Values which Dependabot accepts. Dependabot adds ecosystems and registry types over time. Keep these lists in sync
// with the options reference (and with dependabot_parse.go).

/// `dependabotEcosystems`.
pub const ECOSYSTEMS: &[&str] = &[
    "apm",
    "bazel",
    "bun",
    "bundler",
    "cargo",
    "composer",
    "conda",
    "deno",
    "devcontainers",
    "docker",
    "docker-compose",
    "dotnet-sdk",
    "elm",
    "github-actions",
    "gitsubmodule",
    "gomod",
    "gradle",
    "helm",
    "julia",
    "maven",
    "mix",
    "nix",
    "npm",
    "nuget",
    "opentofu",
    "pip",
    "pre-commit",
    "pub",
    "rust-toolchain",
    "sbt",
    "swift",
    "terraform",
    "uv",
    "vcpkg",
];
const INTERVALS: &[&str] = &["daily", "weekly", "monthly", "quarterly", "semiannually", "yearly", "cron"];
const DAYS: &[&str] = &["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
const REGISTRY_TYPES: &[&str] = &[
    "cargo-registry",
    "composer-repository",
    "docker-registry",
    "git",
    "goproxy-server",
    "hex-organization",
    "hex-repository",
    "maven-repository",
    "npm-registry",
    "nuget-feed",
    "pub-repository",
    "python-index",
    "rubygems-server",
    "terraform-registry",
];
const VERSIONING_STRATEGIES: &[&str] = &["auto", "increase", "increase-if-necessary", "lockfile-only", "widen"];
const ALLOW_DEPENDENCY_TYPES: &[&str] = &["direct", "indirect", "all", "production", "development"];
const IGNORE_UPDATE_TYPES: &[&str] =
    &["version-update:semver-major", "version-update:semver-minor", "version-update:semver-patch"];
const GROUP_UPDATE_TYPES: &[&str] = &["major", "minor", "patch"];

/// `dependabotTimeRegexp`: `^([01][0-9]|2[0-3]):[0-5][0-9]$`.
fn is_time_of_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && ((matches!(b[0], b'0' | b'1') && b[1].is_ascii_digit()) || (b[0] == b'2' && (b'0'..=b'3').contains(&b[1])))
        && (b'0'..=b'5').contains(&b[3])
        && b[4].is_ascii_digit()
}

/// `isMisspelling`: whether got is close enough to want to be a typo of it: one edit for a short key, two for a longer
/// one, or the key with a word added, ignoring case and the difference between "-" and "_".
pub fn is_misspelling(got: &str, want: &str) -> bool {
    let norm = |s: &str| go_to_lower(s).replace('_', "-");
    let (got, want) = (norm(got), norm(want));
    if got.ends_with(&format!("-{want}")) || got.starts_with(&format!("{want}-")) {
        return true; // "word-separator" for "separator"
    }
    let limit = if want.len() >= 8 { 2 } else { 1 };
    edit_distance(&got, &want) <= limit
}

/// `mappingHasKey`: whether the mapping has the key. A key which is present but invalid already caused an error, so
/// reporting that it is missing would only be noise.
fn mapping_has_key(m: &Node, key: &str) -> bool {
    m.kind == Kind::Mapping && m.content.as_chunks::<2>().0.iter().any(|p| p[0].value == key)
}

/// `parseMapping` collected: the entries in the order of the source. The parser of workflows calls a closure with the
/// parser for each entry; the Dependabot parser has state of its own, so it reads the entries first. The order of the
/// errors differs from v2 only among errors of different entries, which the linter sorts.
fn entries(p: &mut Parser<'_>, where_: &str, n: &Node, case_sensitive: bool) -> Vec<Entry> {
    let mut es = Vec::new();
    p.parse_mapping(where_, n, false, case_sensitive, |_, e| es.push(e));
    es
}

fn section_entries(p: &mut Parser<'_>, section: &str, n: &Node) -> Vec<Entry> {
    let mut es = Vec::new();
    p.parse_section_mapping(section, n, false, true, |_, e| es.push(e));
    es
}

struct DependabotParser<'a> {
    p: Parser<'a>,
    /// The positions of the keys which were reported as unexpected (`unexpectedAt`).
    unexpected_at: HashSet<(usize, usize)>,
}

impl DependabotParser<'_> {
    fn error(&mut self, n: &Node, m: impl Into<String>) {
        self.p.error(n, m);
    }

    /// `unexpectedDependabotKey`.
    fn unexpected_key(&mut self, k: &Str, sec: &str, expected: &[&str]) {
        self.unexpected_at.insert((k.pos.line, k.pos.col));
        if expected.len() == 1 {
            // The message of the workflow parser ("expected X key but got Y") reads as two mistakes here
            let m = format!(
                "unexpected key {} for {} section. the only key it takes is {}",
                go_quote(&k.value),
                go_quote(sec),
                go_quote(expected[0])
            );
            self.p.error_at(k.pos, m);
            return;
        }
        self.p.unexpected_key(k, sec, expected);
    }

    /// `missingDependabotKey`: reports a key which the mapping lacks. It does not when the mapping has a key that was
    /// reported as unexpected and is a misspelling of the missing key ("interval" and "intervall"): one mistake is one
    /// finding. An unrelated unexpected key is another mistake, and the missing key is reported as well.
    fn missing_key(&mut self, n: &Node, key: &str, where_: &str) {
        for pair in n.content.as_chunks::<2>().0 {
            let k = &pair[0];
            if self.unexpected_at.contains(&(k.line, k.column)) && is_misspelling(&k.value, key) {
                return;
            }
        }
        self.error(n, format!("{} key is missing in {where_}", go_quote(key)));
    }

    /// `notMapping`: whether the node cannot be parsed as a mapping with required keys. The error was then reported,
    /// so the caller does not report the missing keys as well.
    fn not_mapping(&mut self, where_: &str, n: &Node) -> bool {
        if n.kind == Kind::Mapping && !n.content.is_empty() {
            return false;
        }
        entries(&mut self.p, where_, n, true); // Reports the error
        true
    }

    /// `parseDependabotEnum`: a string which must be one of the values.
    fn parse_enum(&mut self, n: &Node, what: &str, allowed: &[&str]) -> Str {
        let s = self.p.parse_string(n, false);
        if n.kind == Kind::Scalar && !s.value.is_empty() && !allowed.contains(&s.value.as_str()) {
            self.error(n, format!("{what} {} is invalid. expected one of {}", go_quote(&s.value), quotes(allowed)));
        }
        s
    }

    fn parse_enums(&mut self, sec: &str, n: &Node, what: &str, allowed: &[&str]) -> Option<Vec<Str>> {
        let ss = self.p.parse_string_sequence(sec, n, true, false)?;
        for (i, s) in ss.iter().enumerate() {
            if !s.value.is_empty() && !allowed.contains(&s.value.as_str()) && i < n.content.len() {
                let m = format!("{what} {} is invalid. expected one of {}", go_quote(&s.value), quotes(allowed));
                self.error(&n.content[i], m);
            }
        }
        Some(ss)
    }

    /// `parseDependabotInt`: an integer in the range [min, max]. Dependabot does not have expressions, so a string
    /// such as "5" is an error.
    fn parse_int(&mut self, n: &Node, what: &str, min: i64, max: Option<i64>) -> Option<Int> {
        if n.kind != Kind::Scalar || n.tag != "!!int" {
            let m = format!("{what} must be an integer but found {} node with {} tag", n.kind.name(), go_quote(&n.tag));
            self.error(n, m);
            return None;
        }
        let i = self.p.parse_int(n);
        if let Some(i) = &i
            && (i.value < min || max.is_some_and(|max| i.value > max))
        {
            match max {
                None => self.error(n, format!("{what} must be {min} or larger but got {}", i.value)),
                Some(max) => self.error(n, format!("{what} must be between {min} and {max} but got {}", i.value)),
            }
        }
        i
    }

    fn parse_bool(&mut self, n: &Node, what: &str) -> Option<Bool> {
        if n.kind != Kind::Scalar || n.tag != "!!bool" {
            let m = format!("{what} must be a boolean but found {} node with {} tag", n.kind.name(), go_quote(&n.tag));
            self.error(n, m);
            return None;
        }
        self.p.parse_bool(n)
    }

    fn parse_schedule(&mut self, pos: Pos, n: &Node) -> DependabotSchedule {
        let mut s = DependabotSchedule { pos, ..Default::default() };
        if self.not_mapping("\"schedule\" section", n) {
            return s;
        }
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "schedule", n) {
            match id.as_str() {
                "interval" => s.interval = Some(self.parse_enum(&v, "schedule interval", INTERVALS)),
                "day" => s.day = Some(self.parse_enum(&v, "schedule day", DAYS)),
                "time" => {
                    let t = self.p.parse_string(&v, false);
                    if v.kind == Kind::Scalar && !t.value.is_empty() && !is_time_of_day(&t.value) {
                        let m = format!(
                            "schedule time {} is invalid. it must be a time of the day in the format \"HH:MM\"",
                            go_quote(&t.value)
                        );
                        self.error(&v, m);
                    }
                    s.time = Some(t);
                }
                "timezone" => {
                    let t = self.p.parse_string(&v, false);
                    // `time.LoadLocation` accepts the special values "" and "Local", which are not IANA timezone names
                    if v.kind == Kind::Scalar
                        && !t.value.is_empty()
                        && (jactionlint_data::timezones::load_location(&t.value).is_err() || t.value == "Local")
                    {
                        let m = format!("schedule timezone {} is not a valid IANA timezone name", go_quote(&t.value));
                        self.error(&v, m);
                    }
                    s.timezone = Some(t);
                }
                "cronjob" => s.cronjob = Some(self.p.parse_string(&v, false)),
                _ => self.unexpected_key(&k, "schedule", &["interval", "day", "time", "timezone", "cronjob"]),
            }
        }
        match &s.interval {
            None => self.missing_key(n, "interval", "\"schedule\" section"),
            Some(i) if i.value == "cron" && s.cronjob.is_none() => {
                self.missing_key(n, "cronjob", "\"schedule\" section whose interval is \"cron\"")
            }
            Some(_) => {}
        }
        s
    }

    fn parse_commit_message(&mut self, pos: Pos, n: &Node) -> DependabotCommitMessage {
        let mut c = DependabotCommitMessage { pos, ..Default::default() };
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "commit-message", n) {
            match id.as_str() {
                "prefix" => c.prefix = Some(self.p.parse_string(&v, false)),
                "prefix-development" => c.prefix_development = Some(self.p.parse_string(&v, false)),
                "include" => c.include = Some(self.parse_enum(&v, "commit message include", &["scope"])),
                _ => self.unexpected_key(&k, "commit-message", &["prefix", "prefix-development", "include"]),
            }
        }
        c
    }

    fn parse_branch_name(&mut self, pos: Pos, n: &Node) -> DependabotBranchName {
        let mut b = DependabotBranchName { pos, ..Default::default() };
        if self.not_mapping("\"pull-request-branch-name\" section", n) {
            return b;
        }
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "pull-request-branch-name", n) {
            match id.as_str() {
                "separator" => b.separator = Some(self.parse_enum(&v, "branch name separator", &["-", "_", "/"])),
                _ => self.unexpected_key(&k, "pull-request-branch-name", &["separator"]),
            }
        }
        if b.separator.is_none() {
            self.missing_key(n, "separator", "\"pull-request-branch-name\" section");
        }
        b
    }

    fn parse_cooldown(&mut self, pos: Pos, n: &Node) -> DependabotCooldown {
        let mut c = DependabotCooldown { pos, ..Default::default() };
        let max = Some(MAX_COOLDOWN_DAYS);
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "cooldown", n) {
            match id.as_str() {
                "default-days" => {
                    c.has_default_days = true;
                    c.default_days = self.parse_int(&v, "default-days", 0, max);
                }
                "semver-major-days" => c.semver_major_days = self.parse_int(&v, "semver-major-days", 0, max),
                "semver-minor-days" => c.semver_minor_days = self.parse_int(&v, "semver-minor-days", 0, max),
                "semver-patch-days" => c.semver_patch_days = self.parse_int(&v, "semver-patch-days", 0, max),
                "include" => c.include = self.p.parse_string_sequence("include", &v, true, false),
                "exclude" => c.exclude = self.p.parse_string_sequence("exclude", &v, true, false),
                _ => self.unexpected_key(
                    &k,
                    "cooldown",
                    &[
                        "default-days",
                        "semver-major-days",
                        "semver-minor-days",
                        "semver-patch-days",
                        "include",
                        "exclude",
                    ],
                ),
            }
        }
        c
    }

    fn parse_allow(&mut self, n: &Node) -> DependabotAllow {
        let mut a = DependabotAllow { pos: pos_at(n), ..Default::default() };
        if self.not_mapping("\"allow\" item", n) {
            return a;
        }
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "allow", n) {
            match id.as_str() {
                "dependency-name" => a.dependency_name = Some(self.p.parse_string(&v, false)),
                "dependency-type" => {
                    a.dependency_type = Some(self.parse_enum(&v, "dependency type", ALLOW_DEPENDENCY_TYPES))
                }
                _ => self.unexpected_key(&k, "allow", &["dependency-name", "dependency-type"]),
            }
        }
        if a.dependency_name.is_none() && a.dependency_type.is_none() {
            self.error(n, "\"dependency-name\" or \"dependency-type\" key is missing in \"allow\" section");
        }
        a
    }

    fn parse_ignore(&mut self, n: &Node) -> DependabotIgnore {
        let mut i = DependabotIgnore { pos: pos_at(n), ..Default::default() };
        if self.not_mapping("\"ignore\" item", n) {
            return i;
        }
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "ignore", n) {
            match id.as_str() {
                "dependency-name" => i.dependency_name = Some(self.p.parse_string(&v, false)),
                "versions" => i.versions = self.p.parse_string_sequence("versions", &v, true, false),
                "update-types" => {
                    i.update_types = self.parse_enums("update-types", &v, "update type", IGNORE_UPDATE_TYPES)
                }
                _ => self.unexpected_key(&k, "ignore", &["dependency-name", "versions", "update-types"]),
            }
        }
        if i.dependency_name.is_none() {
            self.missing_key(n, "dependency-name", "\"ignore\" section");
        }
        i
    }

    fn parse_group(&mut self, name: Str, n: &Node) -> DependabotGroup {
        let mut g = DependabotGroup { pos: name.pos, ..Default::default() };
        let where_ = format!("group {}", go_quote(&name.value));
        g.name = name;
        for Entry { id, key: k, val: v } in entries(&mut self.p, &where_, n, true) {
            match id.as_str() {
                "applies-to" => {
                    g.applies_to =
                        Some(self.parse_enum(&v, "group applies-to", &["version-updates", "security-updates"]))
                }
                "dependency-type" => {
                    g.dependency_type =
                        Some(self.parse_enum(&v, "group dependency type", &["development", "production"]))
                }
                "group-by" => g.group_by = Some(self.parse_enum(&v, "group-by", &["dependency-name"])),
                "patterns" => g.patterns = self.p.parse_string_sequence("patterns", &v, true, false),
                "exclude-patterns" => {
                    g.exclude_patterns = self.p.parse_string_sequence("exclude-patterns", &v, true, false)
                }
                "update-types" => {
                    g.update_types = self.parse_enums("update-types", &v, "update type", GROUP_UPDATE_TYPES)
                }
                _ => self.unexpected_key(
                    &k,
                    "group",
                    &["applies-to", "dependency-type", "group-by", "patterns", "exclude-patterns", "update-types"],
                ),
            }
        }
        g
    }

    fn parse_groups(&mut self, n: &Node) -> Vec<DependabotGroup> {
        section_entries(&mut self.p, "groups", n).into_iter().map(|e| self.parse_group(e.key, &e.val)).collect()
    }

    /// `parseDependabotList`: a sequence of mappings.
    fn parse_list<T>(&mut self, sec: &str, n: &Node, parse: fn(&mut Self, &Node) -> T) -> Option<Vec<T>> {
        if !self.p.check_sequence(sec, n, true) {
            return None;
        }
        Some(n.content.iter().map(|c| parse(self, c)).collect())
    }

    fn parse_update(&mut self, n: &Node) -> DependabotUpdate {
        let mut u = DependabotUpdate { pos: pos_at(n), ..Default::default() };
        if self.not_mapping("\"updates\" item", n) {
            return u;
        }
        // Keys are tracked by name, not by the parsed value. A key with a value of a wrong type was reported when it
        // was parsed and must not be reported again as missing.
        let mut seen: HashMap<String, Str> = HashMap::new();
        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "updates", n) {
            seen.insert(id.clone(), k.clone());
            match id.as_str() {
                "package-ecosystem" => u.package_ecosystem = Some(self.parse_enum(&v, "package ecosystem", ECOSYSTEMS)),
                "directory" => u.directory = Some(self.p.parse_string(&v, false)),
                "directories" => u.directories = self.p.parse_string_sequence("directories", &v, false, false),
                "schedule" => u.schedule = Some(self.parse_schedule(k.pos, &v)),
                "allow" => u.allow = self.parse_list("allow", &v, Self::parse_allow),
                "assignees" => u.assignees = self.p.parse_string_sequence("assignees", &v, true, false),
                "commit-message" => u.commit_message = Some(self.parse_commit_message(k.pos, &v)),
                "cooldown" => u.cooldown = Some(self.parse_cooldown(k.pos, &v)),
                "exclude-paths" => u.exclude_paths = self.p.parse_string_sequence("exclude-paths", &v, true, false),
                "groups" => u.groups = self.parse_groups(&v),
                "ignore" => u.ignore = self.parse_list("ignore", &v, Self::parse_ignore),
                "insecure-external-code-execution" => {
                    u.insecure_external_code_execution =
                        Some(self.parse_enum(&v, "insecure-external-code-execution", &["allow", "deny"]))
                }
                "labels" => u.labels = self.p.parse_string_sequence("labels", &v, true, false),
                "milestone" => u.milestone = self.parse_int(&v, "milestone", 0, None),
                "multi-ecosystem-group" => u.multi_ecosystem_group = Some(self.p.parse_string(&v, false)),
                "open-pull-requests-limit" => {
                    u.open_pull_requests_limit = self.parse_int(&v, "open-pull-requests-limit", 0, None)
                }
                "patterns" => u.patterns = self.p.parse_string_sequence("patterns", &v, true, false),
                "pull-request-branch-name" => u.pull_request_branch_name = Some(self.parse_branch_name(k.pos, &v)),
                "rebase-strategy" => {
                    u.rebase_strategy = Some(self.parse_enum(&v, "rebase-strategy", &["auto", "disabled"]))
                }
                "registries" => u.registries = self.p.parse_string_or_string_sequence("registries", &v, true, false),
                "reviewers" => u.reviewers = self.p.parse_string_sequence("reviewers", &v, true, false),
                "target-branch" => u.target_branch = Some(self.p.parse_string(&v, false)),
                "vendor" => u.vendor = self.parse_bool(&v, "vendor"),
                "versioning-strategy" => {
                    u.versioning_strategy = Some(self.parse_enum(&v, "versioning-strategy", VERSIONING_STRATEGIES))
                }
                _ => self.unexpected_key(
                    &k,
                    "updates",
                    &[
                        "package-ecosystem",
                        "directory",
                        "directories",
                        "schedule",
                        "allow",
                        "assignees",
                        "commit-message",
                        "cooldown",
                        "exclude-paths",
                        "groups",
                        "ignore",
                        "insecure-external-code-execution",
                        "labels",
                        "milestone",
                        "multi-ecosystem-group",
                        "open-pull-requests-limit",
                        "patterns",
                        "pull-request-branch-name",
                        "rebase-strategy",
                        "registries",
                        "reviewers",
                        "target-branch",
                        "vendor",
                        "versioning-strategy",
                    ],
                ),
            }
        }

        if !seen.contains_key("package-ecosystem") {
            self.missing_key(n, "package-ecosystem", "\"updates\" item");
        }
        match (seen.get("directory"), seen.get("directories")) {
            (None, None) => self.error(n, "\"directory\" or \"directories\" key is missing in \"updates\" item"),
            (Some(_), Some(dirs)) => {
                let pos = dirs.pos;
                self.p.error_at(
                    pos,
                    "\"directory\" and \"directories\" cannot be set at the same time in \"updates\" item. use only one of them",
                );
            }
            _ => {}
        }
        if !seen.contains_key("schedule") && !seen.contains_key("multi-ecosystem-group") {
            self.missing_key(n, "schedule", "\"updates\" item");
        }
        if seen.contains_key("multi-ecosystem-group") && !seen.contains_key("patterns") {
            self.error(
                n,
                "\"patterns\" key is missing in \"updates\" item which sets \"multi-ecosystem-group\". Dependabot requires \"patterns\" to join a multi-ecosystem group",
            );
        }
        u
    }

    fn parse_registry(&mut self, name: Str, n: &Node) -> DependabotRegistry {
        let where_ = format!("registry {}", go_quote(&name.value));
        let mut r = DependabotRegistry { pos: name.pos, name, ..Default::default() };
        if self.not_mapping(&where_, n) {
            return r;
        }
        for Entry { id, key: k, val: v } in entries(&mut self.p, &where_, n, true) {
            match id.as_str() {
                "type" => r.type_ = Some(self.parse_enum(&v, "registry type", REGISTRY_TYPES)),
                "url" => r.url = Some(self.p.parse_string(&v, false)),
                "username" => r.username = Some(self.p.parse_string(&v, false)),
                "password" => r.password = Some(self.p.parse_string(&v, false)),
                "key" => r.key = Some(self.p.parse_string(&v, false)),
                "token" => r.token = Some(self.p.parse_string(&v, false)),
                "replaces-base" => r.replaces_base = self.parse_bool(&v, "replaces-base"),
                // The keys depend on the type of the registry (OIDC settings, etc.). Only require scalars.
                _ => {
                    let value = self.p.parse_string(&v, true);
                    r.settings.push(DependabotSetting { key: k, value });
                }
            }
        }
        if r.type_.is_none() {
            self.missing_key(n, "type", &where_);
        }
        r
    }

    fn parse_registries(&mut self, n: &Node) -> Vec<DependabotRegistry> {
        section_entries(&mut self.p, "registries", n).into_iter().map(|e| self.parse_registry(e.key, &e.val)).collect()
    }

    fn parse_multi_ecosystem_group(&mut self, name: Str, n: &Node) -> DependabotMultiEcosystemGroup {
        let where_ = format!("multi-ecosystem group {}", go_quote(&name.value));
        let mut g = DependabotMultiEcosystemGroup { pos: name.pos, name, ..Default::default() };
        if self.not_mapping(&where_, n) {
            return g;
        }
        for Entry { id, key: k, val: v } in entries(&mut self.p, &where_, n, true) {
            match id.as_str() {
                "schedule" => g.schedule = Some(self.parse_schedule(k.pos, &v)),
                "assignees" => g.assignees = self.p.parse_string_sequence("assignees", &v, true, false),
                "reviewers" => g.reviewers = self.p.parse_string_sequence("reviewers", &v, true, false),
                "labels" => g.labels = self.p.parse_string_sequence("labels", &v, true, false),
                "milestone" => g.milestone = self.parse_int(&v, "milestone", 0, None),
                "target-branch" => g.target_branch = Some(self.p.parse_string(&v, false)),
                "commit-message" => g.commit_message = Some(self.parse_commit_message(k.pos, &v)),
                "pull-request-branch-name" => g.pull_request_branch_name = Some(self.parse_branch_name(k.pos, &v)),
                "open-pull-requests-limit" => {
                    g.open_pull_requests_limit = self.parse_int(&v, "open-pull-requests-limit", 0, None)
                }
                _ => self.unexpected_key(
                    &k,
                    "multi-ecosystem-groups",
                    &[
                        "schedule",
                        "assignees",
                        "reviewers",
                        "labels",
                        "milestone",
                        "target-branch",
                        "commit-message",
                        "pull-request-branch-name",
                        "open-pull-requests-limit",
                    ],
                ),
            }
        }
        if g.schedule.is_none() {
            self.missing_key(n, "schedule", &where_);
        }
        g
    }

    fn parse_multi_ecosystem_groups(&mut self, n: &Node) -> Vec<DependabotMultiEcosystemGroup> {
        section_entries(&mut self.p, "multi-ecosystem-groups", n)
            .into_iter()
            .map(|e| self.parse_multi_ecosystem_group(e.key, &e.val))
            .collect()
    }

    /// `checkDependabotReferences`: the names which updates use but which are not defined.
    fn check_references(&mut self, d: &Dependabot) {
        let registries: HashSet<&str> = d.registries.iter().map(|r| r.name.value.as_str()).collect();
        let groups: HashSet<&str> = d.multi_ecosystem_groups.iter().map(|g| g.name.value.as_str()).collect();

        // A multi-ecosystem group updates only the dependencies matching its patterns, so an update in a group does
        // not duplicate the regular update of the same ecosystem and directory.
        let mut seen: HashMap<(String, String, String, String), Pos> = HashMap::new();

        for u in d.updates() {
            for r in u.registries.iter().flatten() {
                if r.value.is_empty() || r.value == "*" {
                    continue;
                }
                if !registries.contains(r.value.as_str()) {
                    let m = format!("registry {} is not defined in \"registries\" section", go_quote(&r.value));
                    self.p.error_at(r.pos, m);
                }
            }
            if let Some(g) = &u.multi_ecosystem_group
                && !g.value.is_empty()
                && !groups.contains(g.value.as_str())
            {
                let m = format!(
                    "multi-ecosystem group {} is not defined in \"multi-ecosystem-groups\" section",
                    go_quote(&g.value)
                );
                self.p.error_at(g.pos, m);
            }

            let Some(eco) = &u.package_ecosystem else { continue };
            let branch = u.target_branch.as_ref().map(|b| b.value.clone()).unwrap_or_default();
            let group = u.multi_ecosystem_group.as_ref().map(|g| g.value.clone()).unwrap_or_default();
            for dir in u.directories().iter().chain(u.directory.as_ref()) {
                let key = (eco.value.clone(), dir.value.clone(), branch.clone(), group.clone());
                if let Some(prev) = seen.get(&key) {
                    let m = format!(
                        "update for package ecosystem {} and directory {} is duplicated. previously defined at {}",
                        go_quote(&key.0),
                        go_quote(&key.1),
                        prev
                    );
                    self.p.error_at(dir.pos, m);
                    continue;
                }
                seen.insert(key, dir.pos);
            }
        }
    }

    /// `parseDependabot`: the root node of the configuration.
    fn parse(&mut self, doc: &yaml::Document) -> Dependabot {
        self.p.resolve_aliases(doc);
        let n: &Node = &doc.root;
        let mut d = Dependabot { pos: Pos::new(n.line.max(1), n.column.max(1)), ..Default::default() };
        let Some(root) = n.content.first() else {
            self.p.error_id_at(DEPENDABOT_SYNTAX_ID, d.pos, "Dependabot configuration is empty");
            return d;
        };
        d.pos = pos_at(root);

        for Entry { id, key: k, val: v } in section_entries(&mut self.p, "dependabot", root) {
            match id.as_str() {
                "version" => {
                    d.version = self.parse_int(&v, "version", 0, None);
                    if let Some(ver) = &d.version
                        && ver.value != 2
                    {
                        let m = format!("version {} is not supported. Dependabot supports only version 2", ver.value);
                        self.error(&v, m);
                    }
                }
                "updates" => {
                    if self.p.check_sequence("updates", &v, false) {
                        d.updates = Some(v.content.iter().map(|c| self.parse_update(c)).collect());
                    }
                }
                "registries" => d.registries = self.parse_registries(&v),
                "multi-ecosystem-groups" => d.multi_ecosystem_groups = self.parse_multi_ecosystem_groups(&v),
                "enable-beta-ecosystems" => d.enable_beta_ecosystems = self.parse_bool(&v, "enable-beta-ecosystems"),
                _ => self.unexpected_key(
                    &k,
                    "dependabot",
                    &["version", "updates", "registries", "multi-ecosystem-groups", "enable-beta-ecosystems"],
                ),
            }
        }

        if d.version.is_none() && !mapping_has_key(root, "version") {
            self.missing_key(root, "version", "Dependabot configuration");
        }
        if d.updates.is_none() && !mapping_has_key(root, "updates") {
            self.missing_key(root, "updates", "Dependabot configuration");
        }

        self.check_references(&d);
        d
    }
}

/// `ParseDependabot`: parses the source as the Dependabot configuration (.github/dependabot.yml). It returns all
/// errors detected while parsing the input; like the parser of workflows, detecting one error does not stop
/// parsing. The configuration is `None` only when the source is not valid YAML, whose error is then the only one.
pub fn parse_dependabot(src: &str) -> (Option<Dependabot>, Vec<Error>) {
    let doc = match yaml::load(src) {
        Ok(d) => d,
        Err(e) => {
            let m = format!("could not parse as YAML: {}", e.message);
            return (None, vec![Error::new(SYNTAX_CHECK_KIND, "yaml-syntax", e.line, e.column, m)]);
        }
    };
    let mut p = DependabotParser {
        p: Parser::new(src, yaml::source_lines(src), DEPENDABOT_SYNTAX_ID),
        unexpected_at: HashSet::new(),
    };
    let d = p.parse(&doc);
    (Some(d), p.p.errors)
}

#[cfg(test)]
mod tests;
