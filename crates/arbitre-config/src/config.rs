//! The configuration file (config.go): its structure, how it is decoded and checked, "extends", and where it is
//! found.

use std::collections::{BTreeMap, BTreeSet};

use arbitre_core::Error;
use arbitre_core::Severity;
use arbitre_core::gofmt::{go_quote, quotes};
use arbitre_yaml::{Kind, Node};
use indexmap::IndexMap;

use crate::construct::{Any, Ctor};
use crate::glob;
use crate::gopath;
use crate::goregex::GoRegexp;
use crate::ignores::ConfigIgnore;
use crate::online::OnlineOptions;
use crate::registry::{Profile, lookup_renamed, lookup_rule};
use crate::required::{RequiredActionRule, RequiredCheck};
use crate::shellcheck::ShellcheckConfig;
use crate::update::UpdateConfig;

/// One pattern of an "ignore" list (`IgnorePattern`): a rule ID, which ignores every finding of the rule, or a
/// regular expression matched against the messages.
#[derive(Debug, Clone, PartialEq)]
pub struct IgnorePattern {
    /// The rule ID, or empty for a regular expression.
    pub id: String,
    pub regexp: Option<GoRegexp>,
    /// The retired rule ID the pattern was written with, or empty. `id` is then the rule it was merged into, and the
    /// pattern matches only the findings which had the retired ID.
    pub retired: String,
}

impl IgnorePattern {
    /// `ParseIgnorePattern`: a pattern of --ignore, "paths.*.ignore" and inline ignore comments. The error is the one
    /// of Go's regexp package.
    pub fn parse(s: &str) -> Result<IgnorePattern, String> {
        if lookup_rule(s).is_some() {
            return Ok(IgnorePattern { id: s.to_string(), regexp: None, retired: String::new() });
        }
        if let Some(rr) = lookup_renamed(s) {
            return Ok(IgnorePattern { id: rr.id.to_string(), regexp: None, retired: rr.old.to_string() });
        }
        let re = GoRegexp::compile(s)?;
        Ok(IgnorePattern { id: String::new(), regexp: Some(re), retired: String::new() })
    }

    /// The deprecation warning about a retired rule ID, or `None`.
    pub fn deprecation(&self) -> Option<String> {
        lookup_renamed(&self.retired).map(|r| r.renamed_message())
    }

    /// Whether the pattern matches the finding.
    pub fn matches(&self, err: &Error) -> bool {
        if let Some(re) = &self.regexp {
            return re.is_match(&err.message);
        }
        if self.id.is_empty() || self.id != err.id {
            return false;
        }
        self.retired.is_empty() || self.retired == err.retired_id
    }
}

impl std::fmt::Display for IgnorePattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.regexp {
            Some(re) => f.write_str(re.as_str()),
            None if !self.retired.is_empty() => f.write_str(&self.retired),
            None => f.write_str(&self.id),
        }
    }
}

/// Whether one of the patterns matches the finding (`IgnorePatterns.Match`).
pub fn ignore_patterns_match(pats: &[IgnorePattern], err: &Error) -> bool {
    pats.iter().any(|p| p.matches(err))
}

/// `IgnorePatterns.UnmarshalYAML`.
fn decode_ignore_patterns(c: &mut Ctor, n: &Node) -> Option<Vec<IgnorePattern>> {
    if n.is_null() {
        return None;
    }
    if n.kind != Kind::Sequence {
        c.custom_error(n, format!("yaml: \"ignore\" must be a sequence node at line {}, column {}", n.line, n.column));
        return None;
    }
    let mut rs = Vec::new();
    for p in &n.content {
        if p.kind != Kind::Scalar || (!p.tag.is_empty() && p.tag != "!!str") {
            c.custom_error(
                n,
                format!("yaml: \"ignore\" items must be strings at line {}, column {}", p.line, p.column),
            );
            return None;
        }
        match IgnorePattern::parse(&p.value) {
            Ok(r) => rs.push(r),
            Err(e) => {
                c.custom_error(
                    n,
                    format!(
                        "invalid regular expression {} in \"ignore\" at line {}, column {}: {e}",
                        go_quote(&p.value),
                        n.line,
                        n.column
                    ),
                );
                return None;
            }
        }
    }
    Some(rs)
}

/// The configuration of the files matching a pattern of "paths" (`PathConfig`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PathConfig {
    /// Patterns of the findings to ignore, like `--ignore`.
    pub ignore: Vec<IgnorePattern>,
}

/// The value of an option of a rule. The kind is the one of the option in the registry.
#[derive(Debug, Clone, PartialEq)]
pub enum OptionValue {
    Int(i64),
    Number(f64),
    Bool(bool),
    Strings(Vec<String>),
    StringMap(BTreeMap<String, String>),
}

impl OptionValue {
    pub(crate) fn from_registry_default(d: &crate::registry::OptionDefault) -> Option<OptionValue> {
        use crate::registry::OptionDefault as D;
        Some(match d {
            D::None => return None,
            D::Int(i) => OptionValue::Int(*i),
            D::Number(f) => OptionValue::Number(*f),
            D::Bool(b) => OptionValue::Bool(*b),
            D::Strings(ss) => OptionValue::Strings(ss.iter().map(|s| s.to_string()).collect()),
            D::StringMap(m) => OptionValue::StringMap(m.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
        })
    }

    /// The value as a number, for an option of kind int or number.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            OptionValue::Int(i) => Some(*i as f64),
            OptionValue::Number(f) => Some(*f),
            _ => None,
        }
    }
}

/// The configuration of one rule in "rules" (`RuleConfig`): a level, or a mapping of the level and the options.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuleConfig {
    /// The level of the findings. [`Severity::Off`] turns the rule off.
    pub level: Severity,
    /// The options, checked against the registry.
    pub options: BTreeMap<String, OptionValue>,
    /// The options as written, before they are checked, in the order of the file.
    raw: Vec<(String, Any)>,
    level_set: bool,
}

impl RuleConfig {
    /// A configuration with the level.
    pub fn with_level(level: Severity) -> RuleConfig {
        RuleConfig { level, level_set: true, ..Default::default() }
    }

    pub(crate) fn level_set_flag(&self) -> bool {
        self.level_set
    }

    pub(crate) fn set_level_set(&mut self) {
        self.level_set = true;
    }

    pub(crate) fn take_raw(&mut self) -> Vec<(String, Any)> {
        std::mem::take(&mut self.raw)
    }

    /// `RuleConfig.UnmarshalYAML`.
    fn decode(c: &mut Ctor, n: &Node) -> RuleConfig {
        match n.kind {
            Kind::Scalar => {
                match n.value.as_str() {
                    "true" => return RuleConfig::default(),
                    "false" => return RuleConfig::with_level(Severity::Off),
                    _ => {}
                }
                match Severity::parse(&n.value) {
                    Some(lv) => RuleConfig::with_level(lv),
                    None => {
                        c.custom_error(
                            n,
                            format!("{} at line {}, column {}", invalid_severity(&n.value), n.line, n.column),
                        );
                        RuleConfig::default()
                    }
                }
            }
            Kind::Mapping => {
                let mut out = RuleConfig::default();
                for p in n.content.chunks(2).filter(|p| p.len() == 2) {
                    let (k, v) = (&p[0], &p[1]);
                    if k.value == "level" {
                        match Severity::parse(&v.value) {
                            Some(lv) if v.kind == Kind::Scalar => {
                                out.level = lv;
                                out.level_set = true;
                            }
                            _ => {
                                c.custom_error(
                                    n,
                                    format!(
                                        "\"level\" must be one of \"off\", \"info\", \"warn\" and \"error\" at line {}, column {}",
                                        v.line, v.column
                                    ),
                                );
                                return RuleConfig::default();
                            }
                        }
                        continue;
                    }
                    // `v.Decode(&val)`: the error which stopped it is located at the rule, and the errors it
                    // collected are added to those of the config
                    let mut inner = c.nested();
                    let val = inner.any(v);
                    if let Some(e) = inner.failed {
                        c.custom_error(n, e);
                        return RuleConfig::default();
                    }
                    if !inner.errors.is_empty() {
                        c.errors.extend(inner.errors);
                        return RuleConfig::default();
                    }
                    match out.raw.iter_mut().find(|(name, _)| *name == k.value) {
                        Some(e) => e.1 = val,
                        None => out.raw.push((k.value.clone(), val)),
                    }
                }
                out
            }
            _ => {
                c.custom_error(
                    n,
                    format!(
                        "a rule must be configured with a level or a mapping at line {}, column {}",
                        n.line, n.column
                    ),
                );
                RuleConfig::default()
            }
        }
    }
}

/// The error of `ParseSeverity`.
pub fn invalid_severity(s: &str) -> String {
    format!("invalid severity {}. available values are \"off\", \"info\", \"warn\" and \"error\"", go_quote(s))
}

/// The "self-hosted-runner" mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelfHostedRunner {
    /// The labels of self-hosted runners.
    pub labels: Option<Vec<String>>,
    /// Accept only the labels listed in `labels`.
    pub strict_labels: bool,
    /// The hosted-runner providers whose labels are accepted. `None` accepts all of them.
    pub providers: Option<Vec<String>>,
}

pub(crate) const SELF_HOSTED_RUNNER_GO_TYPE: &str = "struct { Labels []string \"yaml:\\\"labels\\\"\"; StrictLabels bool \"yaml:\\\"strict-labels\\\"\"; Providers []string \"yaml:\\\"providers\\\"\" }";

/// The "fix" mapping (`FixConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixConfig {
    /// Restricts --fix to the fixes of these rules. Empty applies all.
    pub rules: Option<Vec<String>>,
}

pub const PLATFORM_GITHUB: &str = "github";
pub const PLATFORM_FORGEJO: &str = "forgejo";
pub const PLATFORM_GITEA: &str = "gitea";
pub const ASSUME_DEFAULT_PERMISSIONS_RESTRICTED: &str = "restricted";
pub const ASSUME_DEFAULT_PERMISSIONS_PERMISSIVE: &str = "permissive";
pub const GENERATED_FILES_REPORT: &str = "report";
pub const GENERATED_FILES_SKIP_POLICY: &str = "skip-policy";
pub const GENERATED_FILES_SKIP: &str = "skip";

/// The names of the hosted-runner providers whose labels the runner-label rule knows (`runnerProviderNames`).
pub const RUNNER_PROVIDER_NAMES: &[&str] = &["blacksmith", "depot", "namespace", "runson", "ubicloud", "warpbuild"];

/// The configuration of arbitre (`Config`), read from `.github/arbitre.yaml` usually.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The profile; `None` is the default profile.
    pub profile: Option<Profile>,
    /// "profile" as written, until it is checked.
    profile_raw: Option<String>,
    /// The config files to inherit from, as written.
    pub extends: Vec<String>,
    /// Turns on the online checks.
    pub online: bool,
    /// "auto" (or true), false or empty, or the path of the baseline file.
    pub baseline: String,
    /// Makes a finding of any level end the run with status 1, like `--strict-exit`.
    pub strict_exit: bool,
    pub online_options: OnlineOptions,
    /// The levels and options of the rules, in the order of the file.
    pub rules: IndexMap<String, RuleConfig>,
    pub self_hosted_runner: SelfHostedRunner,
    /// The names of the configuration variables, or `None` to not check them.
    pub config_variables: Option<Vec<String>>,
    /// The names of the secrets, or `None` to not check them.
    pub config_secrets: Option<Vec<String>>,
    /// The "paths" mapping: glob patterns of files and their configuration, in the order of the file.
    pub paths: IndexMap<String, PathConfig>,
    /// The "ignores" list. The lists of the files of "extends" come first.
    pub ignores: Vec<ConfigIgnore>,
    pub required_actions: Vec<RequiredActionRule>,
    pub required_checks: Vec<RequiredCheck>,
    pub assume_default_permissions: Option<String>,
    pub platform: Option<String>,
    pub generated_files: Option<String>,
    pub fix: FixConfig,
    pub update: UpdateConfig,
    pub shellcheck: ShellcheckConfig,
    /// The file the configuration was read from; empty when it was parsed from bytes.
    pub path: String,
    /// Warnings about deprecated keys. The configuration still works.
    pub deprecations: Vec<String>,
    /// Messages about the file which are not warnings.
    pub notices: Vec<String>,
    /// Notices about the profile left to the default. They are dropped when --profile chooses one.
    pub profile_notices: Vec<String>,
    /// The keys written in the file, nested ones joined with dots, for merging the files of "extends".
    pub(crate) present: BTreeSet<String>,
    /// The configuration was chosen by the user (the user-global file, --config-file), not read from a
    /// repository. Only such a configuration may point the online checks at a host which receives the token.
    pub user_owned: bool,
}

impl Config {
    /// The configured platform: "github" unless the config says another one.
    pub fn platform_name(&self) -> &str {
        self.platform.as_deref().unwrap_or(PLATFORM_GITHUB)
    }

    /// Whether a step can run an action by the URL of its repository (Forgejo and Gitea).
    pub fn allows_url_uses(&self) -> bool {
        matches!(self.platform.as_deref(), Some(PLATFORM_FORGEJO | PLATFORM_GITEA))
    }

    /// Whether the key was written in the file (or a file of "extends").
    pub fn has_key(&self, key: &str) -> bool {
        self.present.contains(key)
    }

    /// `PathConfigs`: the configurations of "paths" whose pattern matches the path, relative to the root of the
    /// project.
    pub fn path_configs(&self, path: &str) -> Vec<&PathConfig> {
        let path = path.replace(std::path::MAIN_SEPARATOR, "/");
        self.paths.iter().filter(|(p, _)| glob::match_unvalidated(p, &path)).map(|(_, c)| c).collect()
    }

    /// Marks the configuration as chosen by the user.
    pub fn set_user_owned(&mut self, owned: bool) {
        self.user_owned = owned;
    }

    /// `userOwned`: the configuration was chosen by the user (--config-file or the user-global one), not by the
    /// repository.
    pub fn user_owned(&self) -> bool {
        self.user_owned
    }
}

/// `ParseConfig`: the bytes of a config file. "extends" is an error here, since it needs the path of the file.
pub fn parse_config(b: &[u8]) -> Result<Config, String> {
    let c = parse_config_inner(b)?;
    if !c.extends.is_empty() {
        return Err("\"extends\" can be used only in a config file. use ReadConfigFile to read it".to_string());
    }
    Ok(c)
}

/// The message of a syntax error of yaml.v4, as `yaml.Unmarshal` returns it. arbitre-yaml does not tell the
/// stage and the context of a syntax error, so they are left out (see docs/rust-port.md). An error without a
/// position is one of decoding the bytes, which yaml.v4 reports from its reader with v2's words.
pub(crate) fn yaml_error_message(e: &arbitre_yaml::YamlError) -> String {
    if e.line == 0 {
        return format!("go-yaml load error in reader at <unknown position>: {}", e.message);
    }
    format!("go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message)
}

/// `parseConfig`: one config file, without resolving "extends".
pub(crate) fn parse_config_inner(b: &[u8]) -> Result<Config, String> {
    let src = arbitre_yaml::decode_first_document(b).map_err(|e| yaml_error_message(&e).replace('\n', " "))?;
    let doc = arbitre_yaml::load(&src).map_err(|e| yaml_error_message(&e).replace('\n', " "))?;
    let root = doc.root.content.first().cloned();
    // A recursive alias is decoded as yaml.v4 decodes it: the node of its anchor, until it meets itself again
    let doc_ctor = Ctor::for_document(&doc.root);

    if let Some(root) = &root {
        crate::rules::validate_config_keys(root, &doc_ctor)?;
    }

    let mut c = Config::default();
    let mut legacy = crate::rules::LegacyConfig::default();
    if let Some(root) = &root {
        let mut ctor = doc_ctor.nested();
        decode_config(&mut ctor, root, &mut c);
        ctor.result().map_err(|e| e.replace('\n', " "))?;
        let mut ctor = doc_ctor.nested();
        crate::rules::decode_legacy(&mut ctor, root, &mut legacy);
        ctor.result().map_err(|e| e.replace('\n', " "))?;
        c.present = crate::rules::present_keys(root);
    }
    c.update.validate()?;

    if let Some(raw) = c.profile_raw.take() {
        let (p, dep) = Profile::parse_config(&raw).map_err(|e| format!("{e} in \"profile\""))?;
        c.profile = Some(p);
        c.deprecations.extend(dep);
    }
    for (pat, pc) in &c.paths {
        if !glob::validate_pattern(pat) {
            return Err(format!("invalid glob pattern {} in \"paths\"", go_quote(pat)));
        }
        for ig in &pc.ignore {
            if let Some(m) = ig.deprecation() {
                c.deprecations.push(format!("\"paths\": {m}"));
            }
        }
    }
    for (i, r) in c.required_actions.iter().enumerate() {
        if r.action.is_empty() {
            return Err(format!("\"action\" is required in \"required-actions\" item at index {i}"));
        }
        let a = &r.action;
        if a.contains('@')
            || a.starts_with("./")
            || a.starts_with(crate::uses::SELF_REPOSITORY_USES_PREFIX)
            || a.starts_with("docker://")
            || !a.contains('/')
        {
            return Err(format!(
                "invalid action {} in \"required-actions\": it must be like \"owner/repo\" without \"@version\"; put the version in \"version\"",
                go_quote(a)
            ));
        }
    }
    if let Some(p) = &c.platform
        && ![PLATFORM_GITHUB, PLATFORM_FORGEJO, PLATFORM_GITEA].contains(&p.as_str())
    {
        return Err(format!(
            "invalid value {} for \"platform\". available values are {}, {} and {}",
            go_quote(p),
            go_quote(PLATFORM_GITHUB),
            go_quote(PLATFORM_FORGEJO),
            go_quote(PLATFORM_GITEA)
        ));
    }
    for n in c.self_hosted_runner.providers.iter().flatten() {
        if !RUNNER_PROVIDER_NAMES.contains(&n.to_lowercase().as_str()) {
            return Err(format!(
                "unknown provider {} in \"self-hosted-runner.providers\". available providers are {}",
                go_quote(n),
                quotes(RUNNER_PROVIDER_NAMES)
            ));
        }
    }
    if let Some(g) = &c.generated_files
        && ![GENERATED_FILES_REPORT, GENERATED_FILES_SKIP_POLICY, GENERATED_FILES_SKIP].contains(&g.as_str())
    {
        return Err(format!(
            "invalid value {} for \"generated-files\". available values are {}, {} and {}",
            go_quote(g),
            go_quote(GENERATED_FILES_REPORT),
            go_quote(GENERATED_FILES_SKIP_POLICY),
            go_quote(GENERATED_FILES_SKIP)
        ));
    }
    if let Some(a) = &c.assume_default_permissions
        && ![ASSUME_DEFAULT_PERMISSIONS_RESTRICTED, ASSUME_DEFAULT_PERMISSIONS_PERMISSIVE].contains(&a.as_str())
    {
        return Err(format!(
            "invalid value {} for \"assume-default-permissions\". available values are {} and {}",
            go_quote(a),
            go_quote(ASSUME_DEFAULT_PERMISSIONS_RESTRICTED),
            go_quote(ASSUME_DEFAULT_PERMISSIONS_PERMISSIVE)
        ));
    }
    c.online_options.validate().map_err(|e| format!("{e} in \"online-options\""))?;
    c.shellcheck.validate()?;
    c.normalize_rules()?;
    c.apply_legacy(&legacy)?;
    Ok(c)
}

/// Decodes the root node into the configuration as `root.Decode(&c)` of yaml.v4 does.
fn decode_config(c: &mut Ctor, root: &Node, cfg: &mut Config) {
    let Some(pairs) = c.mapping(root, "arbitre.Config") else { return };
    for (k, v) in pairs {
        let Some(key) = c.key(k) else { continue };
        c.follow(v, |c, v| decode_config_field(c, &key, v, cfg));
    }
}

/// Decodes the value of a key of the configuration.
fn decode_config_field(c: &mut Ctor, key: &str, v: &Node, cfg: &mut Config) {
    let null = v.is_null();
    match key {
        "profile" => {
            if let Some(s) = c.string(v, "arbitre.Profile") {
                cfg.profile_raw = Some(s).filter(|s| !s.is_empty());
            } else if null {
                cfg.profile_raw = None;
            }
        }
        "extends" => cfg.extends = c.strings(v).unwrap_or_default(),
        "online" => cfg.online = c.bool(v).unwrap_or(if null { false } else { cfg.online }),
        "baseline" => cfg.baseline = c.string(v, "string").unwrap_or_default(),
        "strict-exit" => cfg.strict_exit = c.bool(v).unwrap_or(if null { false } else { cfg.strict_exit }),
        "online-options" => {
            if null {
                cfg.online_options = OnlineOptions::default();
            } else {
                OnlineOptions::decode(c, v, &mut cfg.online_options);
            }
        }
        "rules" => {
            cfg.rules = IndexMap::new();
            if let Some(rs) = c.mapping(v, "map[string]arbitre.RuleConfig") {
                for (rk, rv) in rs {
                    let Some(id) = c.key(rk) else { continue };
                    let rc = c.follow(
                        rv,
                        |c, rv| {
                            if rv.is_null() { RuleConfig::default() } else { RuleConfig::decode(c, rv) }
                        },
                    );
                    cfg.rules.insert(id, rc);
                }
            }
        }
        "self-hosted-runner" => {
            cfg.self_hosted_runner = SelfHostedRunner::default();
            if let Some(ps) = c.mapping(v, SELF_HOSTED_RUNNER_GO_TYPE) {
                for (sk, sv) in ps {
                    let Some(sk) = c.key(sk) else { continue };
                    match sk.as_str() {
                        "labels" => cfg.self_hosted_runner.labels = c.strings(sv),
                        "strict-labels" => cfg.self_hosted_runner.strict_labels = c.bool(sv).unwrap_or(false),
                        "providers" => cfg.self_hosted_runner.providers = c.strings(sv),
                        _ => {}
                    }
                }
            }
        }
        "config-variables" => cfg.config_variables = c.strings(v),
        "config-secrets" => cfg.config_secrets = c.strings(v),
        "paths" => {
            cfg.paths = IndexMap::new();
            if let Some(ps) = c.mapping(v, "map[string]arbitre.PathConfig") {
                for (pk, pv) in ps {
                    let Some(pat) = c.key(pk) else { continue };
                    let pc = c.follow(pv, |c, pv| {
                        let mut pc = PathConfig::default();
                        if let Some(fs) = c.mapping(pv, "arbitre.PathConfig") {
                            for (fk, fv) in fs {
                                if c.key(fk).as_deref() == Some("ignore") {
                                    pc.ignore = c.follow(fv, decode_ignore_patterns).unwrap_or_default();
                                }
                            }
                        }
                        pc
                    });
                    cfg.paths.insert(pat, pc);
                }
            }
        }
        "ignores" => {
            cfg.ignores = Vec::new();
            if let Some(items) = c.sequence(v, "[]arbitre.ConfigIgnore") {
                for it in items {
                    c.follow(it, |c, it| {
                        if it.is_null() {
                            cfg.ignores.push(ConfigIgnore::default());
                            return;
                        }
                        match ConfigIgnore::from_node(it) {
                            Ok(ig) => cfg.ignores.push(ig),
                            Err(e) => c.custom_error(it, e),
                        }
                    });
                }
            }
        }
        "required-actions" => {
            cfg.required_actions = Vec::new();
            if let Some(items) = c.sequence(v, "[]arbitre.RequiredActionRule") {
                for it in items {
                    c.follow(it, |c, it| {
                        if it.is_null() {
                            cfg.required_actions.push(RequiredActionRule::default());
                        } else if let Some(r) = RequiredActionRule::decode(c, it) {
                            cfg.required_actions.push(r);
                        }
                    });
                }
            }
        }
        "required-checks" => {
            cfg.required_checks = Vec::new();
            if let Some(items) = c.sequence(v, "[]arbitre.RequiredCheck") {
                for it in items {
                    c.follow(it, |c, it| {
                        if it.is_null() {
                            cfg.required_checks.push(RequiredCheck::default());
                            return;
                        }
                        match RequiredCheck::from_node(it) {
                            Ok(r) => cfg.required_checks.push(r),
                            Err(e) => c.custom_error(it, e),
                        }
                    });
                }
            }
        }
        "assume-default-permissions" => cfg.assume_default_permissions = c.string(v, "string"),
        "platform" => cfg.platform = c.string(v, "string"),
        "generated-files" => cfg.generated_files = c.string(v, "string"),
        "fix" => {
            cfg.fix = FixConfig::default();
            if let Some(fs) = c.mapping(v, "arbitre.FixConfig") {
                for (fk, fv) in fs {
                    if c.key(fk).as_deref() == Some("rules") {
                        cfg.fix.rules = c.strings(fv);
                    }
                }
            }
        }
        "update" => {
            if null {
                cfg.update = UpdateConfig::default();
            } else {
                UpdateConfig::decode(c, v, &mut cfg.update);
            }
        }
        "shellcheck" => {
            if null {
                cfg.shellcheck = ShellcheckConfig::default();
            } else {
                ShellcheckConfig::decode(c, v, &mut cfg.shellcheck);
            }
        }
        _ => {}
    }
}

/// `maxExtendsDepth`: how deep "extends" chains can be.
pub const MAX_EXTENDS_DEPTH: usize = 10;

/// An error of reading a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
    /// The file (or a file of "extends") does not exist (`errors.Is(err, os.ErrNotExist)`).
    pub not_exist: bool,
    /// The path is under a file which is not a directory (`syscall.ENOTDIR`).
    pub not_dir: bool,
    /// The error comes from a file listed in "extends" (`isExtendsError`).
    pub extends: bool,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    fn plain(message: String) -> ConfigError {
        ConfigError { message, not_exist: false, not_dir: false, extends: false }
    }
}

/// `ReadConfigFile`: reads the config file and the files listed in its "extends", merged.
pub fn read_config_file(path: &str) -> Result<Config, ConfigError> {
    read_config_file_stack(path, &[])
}

fn read_config_file_stack(path: &str, stack: &[String]) -> Result<Config, ConfigError> {
    let b = gopath::read_file(path).map_err(|(e, msg)| ConfigError {
        message: format!("could not read config file {}: {msg}", go_quote(path)),
        not_exist: e.kind() == std::io::ErrorKind::NotFound,
        not_dir: e.raw_os_error() == Some(20),
        extends: false,
    })?;
    let mut c = parse_config_inner(&b)
        .map_err(|e| ConfigError::plain(format!("could not parse config file {}: {e}", go_quote(path))))?;
    c.path = path.to_string();
    for ig in &mut c.ignores {
        ig.path = path.to_string();
    }
    for rc in &mut c.required_checks {
        rc.path = path.to_string();
    }
    for d in &mut c.deprecations {
        *d = format!("config file {}: {d}", go_quote(path));
    }
    if c.extends.is_empty() {
        return Ok(c);
    }

    let abs = gopath::abs(path);
    if stack.contains(&abs) {
        let mut chain = stack.to_vec();
        chain.push(abs);
        return Err(ConfigError::plain(format!(
            "could not parse config file {}: \"extends\" makes a cycle: {}",
            go_quote(path),
            chain.join(" -> ")
        )));
    }
    if stack.len() >= MAX_EXTENDS_DEPTH {
        return Err(ConfigError::plain(format!(
            "could not parse config file {}: \"extends\" is nested more than {MAX_EXTENDS_DEPTH} levels",
            go_quote(path)
        )));
    }
    let mut stack = stack.to_vec();
    stack.push(abs);

    let mut merged = Config::default();
    for e in &c.extends {
        let p = if gopath::is_abs(e) { e.clone() } else { gopath::join(&[&gopath::dir(path), e]) };
        let base = read_config_file_stack(&p, &stack).map_err(|err| ConfigError {
            message: format!(
                "could not load {} listed in \"extends\" of config file {}: {}",
                go_quote(e),
                go_quote(path),
                err.message
            ),
            not_exist: err.not_exist,
            not_dir: err.not_dir,
            extends: true,
        })?;
        merged.merge(&base);
    }
    merged.merge(&c);
    merged.path = path.to_string();
    merged.extends = c.extends.clone();
    Ok(merged)
}

impl Config {
    /// `merge`: the settings written in `over`, on top of these. Mappings (rules, paths) are merged by key and
    /// everything else is replaced.
    pub fn merge(&mut self, over: &Config) {
        let has = |k: &str| over.present.contains(k);
        if has("profile") {
            self.profile = over.profile;
        }
        for (id, rc) in &over.rules {
            self.rules.insert(id.clone(), rc.clone());
        }
        if has("online") {
            self.online = over.online;
        }
        if has("baseline") {
            self.baseline = over.baseline.clone();
        }
        if has("strict-exit") {
            self.strict_exit = over.strict_exit;
        }
        if has("online-options") {
            self.online_options = self.online_options.overlay(&over.online_options);
        }
        if has("self-hosted-runner.labels") {
            self.self_hosted_runner.labels = over.self_hosted_runner.labels.clone();
        }
        if has("self-hosted-runner.strict-labels") {
            self.self_hosted_runner.strict_labels = over.self_hosted_runner.strict_labels;
        }
        if has("self-hosted-runner.providers") {
            self.self_hosted_runner.providers = over.self_hosted_runner.providers.clone();
        }
        if has("config-variables") {
            self.config_variables = over.config_variables.clone();
        }
        if has("config-secrets") {
            self.config_secrets = over.config_secrets.clone();
        }
        for (p, pc) in &over.paths {
            self.paths.insert(p.clone(), pc.clone());
        }
        self.ignores.extend(over.ignores.iter().cloned());
        if has("required-actions") {
            self.required_actions = over.required_actions.clone();
        }
        if has("required-checks") {
            self.required_checks = over.required_checks.clone();
        }
        if has("platform") {
            self.platform = over.platform.clone();
        }
        if has("generated-files") {
            self.generated_files = over.generated_files.clone();
        }
        if has("assume-default-permissions") {
            self.assume_default_permissions = over.assume_default_permissions.clone();
        }
        if has("fix.rules") {
            self.fix.rules = over.fix.rules.clone();
        }
        for k in crate::update::UPDATE_CONFIG_KEYS {
            if has(&format!("update.{k}")) {
                self.update.merge(&over.update, k);
            }
        }
        if has("shellcheck.rcfile") {
            self.shellcheck.rcfile = over.shellcheck.rcfile.clone();
        }
        if has("shellcheck.args") {
            self.shellcheck.args = over.shellcheck.args.clone();
        }
        if has("shellcheck.enable") {
            self.shellcheck.enable = over.shellcheck.enable.clone();
        }
        if has("shellcheck.reenable") {
            self.shellcheck.reenable = over.shellcheck.reenable.clone();
        }
        self.deprecations.extend(over.deprecations.iter().cloned());
        self.notices.extend(over.notices.iter().cloned());
        self.profile_notices.extend(over.profile_notices.iter().cloned());
        self.present.extend(over.present.iter().cloned());
    }

    /// `noteActionlintFile`: the notice that a config file with a name of actionlint was read without a profile.
    fn note_actionlint_file(&mut self, name: &str, shown: &str) {
        if !name.starts_with("actionlint.") || self.has_key("profile") {
            return;
        }
        self.profile_notices.push(format!(
            "config file {} was read as an arbitre config. it sets no \"profile\", so the default profile applies, which has more rules than actionlint. add \"profile: correctness\" to the file or run with --profile correctness for the checks of actionlint. see https://arbitre.jdx.dev/actionlint",
            go_quote(shown)
        ));
    }
}

/// `configFileNames`: the names of config files in `.github`, in order of precedence. The names of jactionlint, as
/// arbitre was called before v3, are still read with a deprecation warning ([`LEGACY_CONFIG_FILE_NAMES`]).
pub const CONFIG_FILE_NAMES: &[&str] =
    &["arbitre.yaml", "arbitre.yml", "jactionlint.yaml", "jactionlint.yml", "actionlint.yaml", "actionlint.yml"];

/// The names of the config files of jactionlint, the name of arbitre before v3. A file with one of them is read when
/// no file of arbitre exists, with a warning that asks to rename it. v4 will stop reading them.
pub const LEGACY_CONFIG_FILE_NAMES: &[&str] = &["jactionlint.yaml", "jactionlint.yml"];

/// `globalConfigDirs`: the directories under `$XDG_CONFIG_HOME` and the names of the files in them.
pub const GLOBAL_CONFIG_DIRS: &[(&str, &[&str])] = &[
    ("arbitre", &["arbitre.yaml", "arbitre.yml"]),
    ("jactionlint", LEGACY_CONFIG_FILE_NAMES),
    ("actionlint", &["actionlint.yaml", "actionlint.yml"]),
];

/// The name of arbitre for a config file name of jactionlint (`jactionlint.yml` is `arbitre.yml`), or `None` for
/// another name.
fn renamed_config_file(name: &str) -> Option<String> {
    LEGACY_CONFIG_FILE_NAMES.contains(&name).then(|| name.replacen("jactionlint", "arbitre", 1))
}

impl Config {
    /// The warning that the config file `shown` has the name of jactionlint and is read in place of `renamed`.
    fn note_legacy_file(&mut self, shown: &str, renamed: &str) {
        self.deprecations.push(format!(
            "config file {} has the name of jactionlint, which is now arbitre. rename it to {}: the file is still read in v3, but v4 will stop reading it",
            go_quote(shown),
            go_quote(renamed)
        ));
    }

    /// The warning that the config file `ignored` of jactionlint is not read, because the file `read` of arbitre is.
    fn note_ignored_legacy_file(&mut self, ignored: &str, read: &str) {
        self.deprecations.push(format!(
            "config file {} is ignored since {} exists. jactionlint is now arbitre: merge the old file into the new one and remove it",
            go_quote(ignored),
            go_quote(read)
        ));
    }
}

/// `loadRepoConfig`: the config file in `.github` of the repository at `root`, or `None` when there is none.
pub fn load_repo_config(root: &str) -> Result<Option<Config>, ConfigError> {
    for f in CONFIG_FILE_NAMES {
        let p = gopath::join(&[root, ".github", f]);
        match read_config_file(&p) {
            Err(e) if e.not_exist && !e.extends => continue,
            Err(e) => return Err(e),
            Ok(mut c) => {
                let shown = format!(".github/{f}");
                c.note_actionlint_file(f, &shown);
                if let Some(renamed) = renamed_config_file(f) {
                    c.note_legacy_file(&shown, &format!(".github/{renamed}"));
                } else if f.starts_with("arbitre.") {
                    for old in LEGACY_CONFIG_FILE_NAMES {
                        if std::fs::metadata(gopath::join(&[root, ".github", old])).is_ok() {
                            c.note_ignored_legacy_file(&format!(".github/{old}"), &shown);
                        }
                    }
                }
                return Ok(Some(c));
            }
        }
    }
    Ok(None)
}

/// `loadGlobalConfig`: the user-global config file in `$XDG_CONFIG_HOME/arbitre/` (or `.config/arbitre/` in
/// the home directory), with its path, or `None` when there is none. `$XDG_CONFIG_HOME/jactionlint/` is still read,
/// with a warning, when the directory of arbitre has no config file.
pub fn load_global_config() -> Result<Option<(Config, String)>, ConfigError> {
    let dir = match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if gopath::is_abs(&d) => d,
        _ => match gopath::user_home_dir() {
            Some(h) => gopath::join(&[&h, ".config"]),
            None => return Ok(None),
        },
    };
    for (d, files) in GLOBAL_CONFIG_DIRS {
        for f in *files {
            let p = gopath::join(&[&dir, d, f]);
            match read_config_file(&p) {
                Err(e) if (e.not_exist || e.not_dir) && !e.extends => continue,
                Err(e) => {
                    return Err(ConfigError { message: format!("global config file: {}", e.message), ..e });
                }
                Ok(mut c) => {
                    c.note_actionlint_file(f, &p);
                    if let Some(renamed) = renamed_config_file(f) {
                        c.note_legacy_file(&p, &gopath::join(&[&dir, "arbitre", &renamed]));
                    } else if *d == "arbitre" {
                        for old in LEGACY_CONFIG_FILE_NAMES {
                            let o = gopath::join(&[&dir, "jactionlint", old]);
                            if std::fs::metadata(&o).is_ok() {
                                c.note_ignored_legacy_file(&o, &p);
                            }
                        }
                    }
                    return Ok(Some((c, p)));
                }
            }
        }
    }
    Ok(None)
}

/// `ConfigSchemaURL`: where the JSON schema of the config file is published.
pub const CONFIG_SCHEMA_URL: &str = "https://raw.githubusercontent.com/jdx/arbitre/main/schema/arbitre-config.json";

/// The content of the config file which `arbitre -init-config` writes.
pub fn default_config_file() -> String {
    DEFAULT_CONFIG_FILE.replace("{SCHEMA_URL}", CONFIG_SCHEMA_URL)
}

/// `writeDefaultConfigFile`.
pub fn write_default_config_file(path: &str) -> Result<(), String> {
    std::fs::write(path, default_config_file()).map_err(|e| {
        format!(
            "could not write default configuration file at {}: {}",
            go_quote(path),
            gopath::path_error("open", path, &e)
        )
    })
}

const DEFAULT_CONFIG_FILE: &str = r#"# yaml-language-server: $schema={SCHEMA_URL}
# Rules are enabled by profile, and each profile includes the one before it.
# "correctness" is what actionlint checks plus the bug detectors of arbitre.
# "default" adds the security posture and policy rules worth failing a build on.
# "pedantic" adds the noisy and opinionated rules. The --profile flag overrides
# this. See https://arbitre.jdx.dev/rules for all rule IDs.
#profile: default

# Turn on the checks which query the GitHub API (impostor commits, known
# vulnerable actions, archived repositories, ...). Same as the --online flag.
# See https://arbitre.jdx.dev/usage#online-checks
#online: false

# Set the level of a rule by its ID: "error" (fails the run), "warn", "info" or
# "off". A rule with options takes a mapping.
rules:
#  unpinned-uses: error
#  require-shell: off
#  max-run-lines:
#    level: warn
#    max: 80

# Config files to inherit from. Relative paths are resolved from this file. Later
# files win and this file wins over all of them.
#extends:
#  - ../shared/arbitre.yaml

self-hosted-runner:
  # Labels of self-hosted runner in array of strings.
  labels: []

# Configuration variables in array of strings defined in your repository or
# organization. `null` means disabling configuration variables check.
# Empty array means no configuration variable is allowed.
config-variables: null

# Secrets in array of strings defined in your repository or organization.
# `null` means disabling secrets check. Empty array means no secret is allowed.
config-secrets: null

# Configuration for file paths. The keys are glob patterns to match to file
# paths relative to the repository root. The values are the configurations for
# the file paths. Note that the path separator is always '/'.
# The following configurations are available.
#
# "ignore" is an array of rule IDs or regular expression patterns. Errors of the
# rules and errors with matched messages are ignored. This is similar to the
# "--ignore" command line option.
paths:
#  .github/workflows/**/*.yml:
#    ignore: [unpinned-uses, 'some message']

# Durable ignores. Each item accepts the findings of rule(s) "rule" in the places
# matched by "file" (glob), "job" (ID), "step" (id or name) and "uses" (a pattern
# like "actions/checkout", "actions/*" or "/regex/"). At least one of them is
# required. They are matched by the structure of the workflow, not by line, so a
# tool rewriting a "uses:" line (Renovate, Dependabot) does not drop them.
# "reason" is for readers. After the day "expires" (YYYY-MM-DD) the entry stops
# ignoring and is reported by the expired-ignore rule.
#ignores:
#  - rule: unpinned-uses
#    uses: actions/checkout
#    file: .github/workflows/release.yaml
#    reason: pinned by an organization ruleset
#    expires: "2027-06-30"

# Controls what permissions are assumed for a caller workflow that declares no
# "permissions:" block at all when checking reusable workflow calls. Unset, the
# permissive default is assumed. Set to "restricted" to assume GitHub's
# restricted default token. Set to "permissive" to assume write on every scope.
#assume-default-permissions: restricted

# What to do with a file whose first comment says that a tool wrote it ("DO NOT
# EDIT", "automatically generated by gh-aw"). The author fixes the generator,
# not the file. "skip-policy" (the default) does not report the rules of the
# policy and style groups there, "report" treats the file like any other, and
# "skip" reports nothing.
#generated-files: skip-policy
"#;
