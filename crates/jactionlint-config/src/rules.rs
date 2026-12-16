//! The "rules" mapping and the keys of the configuration (config_rules.go): the level and the options each rule runs
//! with, the checks of unknown keys and their suggestions, and the deprecated keys which "rules" replaced.

use std::collections::{BTreeMap, BTreeSet};

use jactionlint_core::Severity;
use jactionlint_core::gofmt::{go_quote, quotes};
use jactionlint_yaml::{Kind, Node};

use crate::config::{Config, OptionValue, RuleConfig};
use crate::construct::{Any, Ctor};
use crate::registry::{OptionKind, Profile, RuleInfo, RuleOption, lookup_renamed, lookup_rule, rules};

impl Config {
    /// The profile the configuration runs with: the default profile when it sets none.
    pub fn effective_profile(&self) -> Profile {
        self.profile.unwrap_or(Profile::Default)
    }

    /// `RuleLevel`: the level the rule runs at: the one written in "rules", or else the default level of the rule
    /// when the profile includes it, or else off. Unknown IDs (custom rules) are errors.
    pub fn rule_level(&self, id: &str) -> Severity {
        let Some(info) = lookup_rule(id) else { return Severity::Error };
        if let Some(rc) = self.rules.get(id) {
            return rc.level;
        }
        if id == "required-actions" && !self.required_actions.is_empty() {
            return info.default_level;
        }
        if id == "unreachable-required-check" && !self.required_checks.is_empty() {
            return info.default_level;
        }
        if info.opt_in {
            return Severity::Off;
        }
        if info.online {
            return info.default_level;
        }
        match info.profile {
            Some(p) if self.effective_profile().includes(p) => info.default_level,
            _ => Severity::Off,
        }
    }

    /// `RuleEnabled`.
    pub fn rule_enabled(&self, id: &str) -> bool {
        self.rule_level(id) != Severity::Off
    }

    /// `RuleRuns`: whether the rule runs in a run with the online checks on or off.
    pub fn rule_runs(&self, id: &str, online: bool) -> bool {
        if lookup_rule(id).is_some_and(|i| i.online) && !online {
            return false;
        }
        self.rule_enabled(id)
    }

    /// `RuleOption`: the value of the option written in "rules", or else its default.
    pub fn rule_option(&self, id: &str, name: &str) -> Option<OptionValue> {
        if let Some(v) = self.rules.get(id).and_then(|rc| rc.options.get(name)) {
            return Some(v.clone());
        }
        lookup_rule(id).and_then(|i| i.option(name)).and_then(option_default)
    }

    /// The value of a numeric option as a float (`ruleOptionNumber`).
    pub fn rule_option_number(&self, id: &str, name: &str) -> Option<f64> {
        self.rule_option(id, name).and_then(|v| v.as_number())
    }

    /// The value of an integer option.
    pub fn rule_option_int(&self, id: &str, name: &str) -> Option<i64> {
        match self.rule_option(id, name)? {
            OptionValue::Int(i) => Some(i),
            _ => None,
        }
    }

    /// The value of a boolean option (`ruleOptionBool`).
    pub fn rule_option_bool(&self, id: &str, name: &str) -> Option<bool> {
        match self.rule_option(id, name)? {
            OptionValue::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// The value of a list option (`RuleOptionStrings`).
    pub fn rule_option_strings(&self, id: &str, name: &str) -> Option<Vec<String>> {
        match self.rule_option(id, name)? {
            OptionValue::Strings(s) => Some(s),
            _ => None,
        }
    }

    /// The value of a mapping option (`ruleOptionStringMap`).
    pub fn rule_option_string_map(&self, id: &str, name: &str) -> Option<BTreeMap<String, String>> {
        match self.rule_option(id, name)? {
            OptionValue::StringMap(m) => Some(m),
            _ => None,
        }
    }

    /// `ruleConfigured`: whether "rules" has an entry for the rule.
    pub fn rule_configured(&self, id: &str) -> bool {
        self.rules.contains_key(id)
    }

    /// `auditPedantic`: whether the pedantic checks of the audit run: the option "pedantic", or else whether the
    /// profile is pedantic.
    pub fn audit_pedantic(&self, id: &str) -> bool {
        self.rule_option_bool(id, "pedantic").unwrap_or(self.profile == Some(Profile::Pedantic))
    }

    /// `normalizeRules`: checks "rules" against the registry and fills in the default level of the rules configured
    /// with options only.
    pub(crate) fn normalize_rules(&mut self) -> Result<(), String> {
        for (id, rc) in self.rules.iter_mut() {
            let Some(info) = lookup_rule(id) else {
                return Err(format!("unknown rule ID {} in \"rules\"{}", go_quote(id), suggest_rule_id(id)));
            };
            if !rc.level_set_flag() {
                rc.level = info.default_level;
                rc.set_level_set();
            }
            for (name, v) in rc.take_raw() {
                let Some(opt) = info.option(&name) else {
                    return Err(format!(
                        "unknown option {} for rule {} in \"rules\"{}",
                        go_quote(&name),
                        go_quote(id),
                        suggest_option(&name, info)
                    ));
                };
                let mut res = normalize_option(opt, &v);
                if let Ok(OptionValue::Int(n)) = &res
                    && opt.kind == OptionKind::Int
                    && *n < opt.min
                {
                    res = Err(format!("it must be at least {}", opt.min));
                }
                if let Ok(nv) = &res
                    && opt.validated
                    && let Err(e) = validate_option(id, opt.name, nv)
                {
                    res = Err(e);
                }
                match res {
                    Ok(nv) => {
                        rc.options.insert(name, nv);
                    }
                    Err(e) => {
                        return Err(format!(
                            "invalid value {} for option {} of rule {} in \"rules\": {e}",
                            v.go_v(),
                            go_quote(&name),
                            go_quote(id)
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// `applyLegacy`: the deprecated keys as entries of "rules", with a deprecation message for each key. A rule in
    /// "rules" wins over a deprecated key.
    pub(crate) fn apply_legacy(&mut self, l: &LegacyConfig) -> Result<(), String> {
        let es = l.entries()?;
        let mut prev = "";
        for e in &es {
            if !self.rules.contains_key(e.rule) {
                self.rules.insert(e.rule.to_string(), e.rc.clone());
            }
            if e.key != prev {
                self.deprecations.push(format!(
                    "{} is deprecated and will be removed in a future version. use {} instead. run \"jactionlint --migrate-config\" to rewrite the file",
                    go_quote(e.key),
                    e.instead
                ));
                prev = e.key;
            }
        }
        Ok(())
    }
}

/// The default of the option, as a value.
pub fn option_default(o: &RuleOption) -> Option<OptionValue> {
    OptionValue::from_registry_default(&o.default)
}

/// `normalizeOption`: the value as written, converted to the kind of the option.
fn normalize_option(opt: &RuleOption, v: &Any) -> Result<OptionValue, String> {
    match opt.kind {
        OptionKind::Int => match v {
            Any::Int(i) if *i >= 0 => Ok(OptionValue::Int(*i)),
            Any::Uint(_) => Err(format!("it is too large: the greatest value is {}", i64::MAX)),
            _ => Err("it must be a non-negative integer".to_string()),
        },
        OptionKind::Number => {
            let f = match v {
                Any::Int(i) => *i as f64,
                Any::Uint(u) => *u as f64,
                Any::Float(f) => *f,
                _ => return Err("it must be a non-negative number".to_string()),
            };
            if f.is_nan() || f.is_infinite() || f < 0.0 {
                return Err("it must be a non-negative number".to_string());
            }
            Ok(OptionValue::Number(f))
        }
        OptionKind::Bool => match v {
            Any::Bool(b) => Ok(OptionValue::Bool(*b)),
            _ => Err("it must be true or false".to_string()),
        },
        OptionKind::StringMap => {
            let Any::StrMap(m) = v else { return Err("it must be a mapping".to_string()) };
            let mut ret = BTreeMap::new();
            // Go ranges over the map in a random order; the keys are taken in order so that the error is stable
            let mut sorted: Vec<&(String, Any)> = m.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            for (k, e) in sorted {
                let Any::Str(s) = e else { return Err(format!("the value of {} must be a string", go_quote(k))) };
                ret.insert(k.clone(), s.clone());
            }
            Ok(OptionValue::StringMap(ret))
        }
        OptionKind::Strings => {
            let Any::Seq(items) = v else { return Err("it must be a list of strings".to_string()) };
            let mut ss = Vec::new();
            for it in items {
                let Any::Str(s) = it else { return Err("it must be a list of strings".to_string()) };
                ss.push(s.clone());
            }
            Ok(OptionValue::Strings(ss))
        }
    }
}

/// The `Validate` functions of the options of the rules, which live in the files of the rules in v2.
fn validate_option(id: &str, name: &str, v: &OptionValue) -> Result<(), String> {
    match (id, name, v) {
        ("forbidden-uses", "images-allow" | "images-deny", OptionValue::Strings(ss)) => {
            ss.iter().try_for_each(|s| parse_image_pattern(s))
        }
        ("mutable-runner-label", "pin", OptionValue::StringMap(m)) => {
            let re = crate::goregex::GoRegexp::compile(r"(?i)^(ubuntu|windows|macos)-latest(-.+)?$").expect("valid");
            for (from, to) in m {
                if to.trim().is_empty() || re.is_match(to) {
                    return Err(format!(
                        "the label for {} must be a fixed label, not {}",
                        go_quote(from),
                        go_quote(to)
                    ));
                }
            }
            Ok(())
        }
        ("unpinned-uses", "policies", OptionValue::StringMap(m)) => {
            for (pat, pol) in m {
                parse_uses_policy_pattern(pat)?;
                if !matches!(pol.as_str(), "hash-pin" | "ref-pin" | "any" | "immutable-release") {
                    return Err(format!(
                        "policy {} of {} is invalid. available policies are \"hash-pin\", \"ref-pin\", \"immutable-release\" and \"any\"",
                        go_quote(pol),
                        go_quote(pat)
                    ));
                }
            }
            Ok(())
        }
        ("unpinned-images", "policies", OptionValue::StringMap(m)) => {
            for (pat, pol) in m {
                parse_image_pattern(pat)?;
                if !matches!(pol.as_str(), "hash-pin" | "tag-pin" | "ref-pin" | "any") {
                    return Err(format!(
                        "policy {} of {} is invalid. available policies are \"hash-pin\", \"tag-pin\" and \"any\"",
                        go_quote(pol),
                        go_quote(pat)
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The checks of `parseImagePattern` (image_ref.go).
fn parse_image_pattern(s: &str) -> Result<(), String> {
    if s.is_empty() || s.contains([' ', '\t', '@']) || s.contains("://") {
        return Err(format!(
            "pattern {} is invalid. it must look like \"*\", \"ghcr.io/owner/*\", \"registry.example.com/team/image\" or \"node:20\"",
            go_quote(s)
        ));
    }
    Ok(())
}

/// The checks of `parseUsesPattern` (rule_unpinned_uses.go).
fn parse_uses_policy_pattern(s: &str) -> Result<(), String> {
    if s.is_empty() || s.contains(['@', ' ', '\t']) || s.contains("://") {
        return Err(format!(
            "pattern {} is invalid. it must look like \"*\", \"owner/*\", \"owner/repo\" or \"owner/repo/path\"",
            go_quote(s)
        ));
    }
    if s == "*" {
        return Ok(());
    }
    let mut parts: Vec<&str> = s.strip_suffix('/').unwrap_or(s).split('/').collect();
    if parts.last() == Some(&"*") {
        parts.pop();
    }
    if parts.iter().any(|p| p.is_empty() || p.contains('*')) {
        return Err(format!(
            "pattern {} is invalid. \"*\" is only allowed as the whole pattern or as the last part like \"owner/*\"",
            go_quote(s)
        ));
    }
    if parts.is_empty() {
        return Err(format!("pattern {} is invalid", go_quote(s)));
    }
    Ok(())
}

/// The keys which "rules" replaced (`legacyConfig`).
#[derive(Debug, Clone, Default)]
pub(crate) struct LegacyConfig {
    timeout_minutes: Option<(Option<bool>, f64)>,
    bools: BTreeMap<&'static str, bool>,
    max_run_lines: Option<i64>,
}

/// `legacyBoolKeys`: the deprecated boolean keys and the rule each turns on.
pub(crate) const LEGACY_BOOL_KEYS: &[(&str, &str)] = &[
    ("require-commit-hash", "unpinned-uses"),
    ("require-permissions", "missing-permissions"),
    ("require-checkout-before-local-action", "local-action-checkout"),
    ("require-expression-wrapping", "require-expression-wrapping"),
    ("check-falsy-ternary", "unsound-ternary"),
    ("check-workflow-run-names", "workflow-run-names"),
    ("require-shell", "require-shell"),
];

const LEGACY_TIMEOUT_MINUTES_GO_TYPE: &str =
    "struct { Required *bool \"yaml:\\\"required\\\"\"; Max float64 \"yaml:\\\"max\\\"\" }";

/// Decodes the deprecated keys as `root.Decode(&legacy)` does.
pub(crate) fn decode_legacy(c: &mut Ctor, root: &Node, l: &mut LegacyConfig) {
    let Some(pairs) = c.mapping(root, "jactionlint.legacyConfig") else { return };
    for (k, v) in pairs {
        let Some(key) = c.key(k) else { continue };
        c.follow(v, |c, v| decode_legacy_field(c, &key, v, l));
    }
}

/// Decodes the value of a key of the deprecated configuration.
fn decode_legacy_field(c: &mut Ctor, key: &str, v: &Node, l: &mut LegacyConfig) {
    let null = v.is_null();
    if let Some((name, _)) = LEGACY_BOOL_KEYS.iter().find(|(name, _)| *name == key) {
        match c.bool(v) {
            Some(b) => {
                l.bools.insert(name, b);
            }
            None if null => {
                l.bools.remove(name);
            }
            None => {
                l.bools.insert(name, false);
            }
        }
        return;
    }
    match key {
        "max-run-lines" => l.max_run_lines = c.int(v).or((!null).then_some(0)),
        "timeout-minutes" => {
            if null {
                l.timeout_minutes = None;
                return;
            }
            let mut t = (None, 0.0);
            if let Some(ps) = c.mapping(v, LEGACY_TIMEOUT_MINUTES_GO_TYPE) {
                for (tk, tv) in ps {
                    match c.key(tk).as_deref() {
                        Some("required") => t.0 = c.bool(tv).or((!tv.is_null()).then_some(false)),
                        Some("max") => t.1 = c.float(tv).unwrap_or(0.0),
                        _ => {}
                    }
                }
            }
            l.timeout_minutes = Some(t);
        }
        _ => {}
    }
}

/// One rule which a deprecated key stands for (`legacyEntry`).
pub(crate) struct LegacyEntry {
    pub key: &'static str,
    pub rule: &'static str,
    pub rc: RuleConfig,
    /// The replacement in the deprecation message. It is the same for all the entries of a key.
    pub instead: String,
}

impl LegacyConfig {
    /// `entries`: the deprecated keys as the rules replacing them, in a fixed order.
    pub(crate) fn entries(&self) -> Result<Vec<LegacyEntry>, String> {
        let mut ret = Vec::new();
        for (key, rule) in LEGACY_BOOL_KEYS {
            let Some(v) = self.bools.get(key) else { continue };
            let (level, name) = if *v { (Severity::Error, "error") } else { (Severity::Off, "off") };
            ret.push(LegacyEntry {
                key,
                rule,
                rc: RuleConfig::with_level(level),
                instead: format!("\"rules: {{{rule}: {name}}}\""),
            });
        }
        if let Some(n) = self.max_run_lines {
            if n < 0 {
                return Err(format!("\"max-run-lines\" must not be negative but got {n}"));
            }
            if n > 0 {
                let mut rc = RuleConfig::with_level(Severity::Error);
                rc.options.insert("max".to_string(), OptionValue::Int(n));
                ret.push(LegacyEntry {
                    key: "max-run-lines",
                    rule: "max-run-lines",
                    rc,
                    instead: format!("\"rules: {{max-run-lines: {{level: error, max: {n}}}}}\""),
                });
            } else {
                ret.push(LegacyEntry {
                    key: "max-run-lines",
                    rule: "max-run-lines",
                    rc: RuleConfig::with_level(Severity::Off),
                    instead: "\"rules: {max-run-lines: off}\"".to_string(),
                });
            }
        }
        if let Some((required, max)) = self.timeout_minutes {
            if max.is_nan() || max.is_infinite() || max < 0.0 {
                return Err(format!(
                    "\"max\" in \"timeout-minutes\" must be a non-negative number, but got {}",
                    jactionlint_core::gofmt::go_format_float(max)
                ));
            }
            let mut instead = "\"rules: {timeout-too-long: {level: error, max: ...}}\"".to_string();
            if let Some(r) = required {
                instead = "\"rules: {missing-timeout: error, timeout-too-long: {level: error, max: ...}}\"".to_string();
                let level = if r { Severity::Error } else { Severity::Off };
                ret.push(LegacyEntry {
                    key: "timeout-minutes",
                    rule: "missing-timeout",
                    rc: RuleConfig::with_level(level),
                    instead: instead.clone(),
                });
            }
            if max > 0.0 {
                let mut rc = RuleConfig::with_level(Severity::Error);
                rc.options.insert("max".to_string(), OptionValue::Number(max));
                ret.push(LegacyEntry { key: "timeout-minutes", rule: "timeout-too-long", rc, instead });
            }
        }
        Ok(ret)
    }
}

/// `configTopKeys`: the keys of the configuration, the deprecated ones last.
pub const CONFIG_TOP_KEYS: &[&str] = &[
    "profile",
    "extends",
    "rules",
    "online",
    "online-options",
    "baseline",
    "self-hosted-runner",
    "config-variables",
    "config-secrets",
    "paths",
    "ignores",
    "required-actions",
    "required-checks",
    "assume-default-permissions",
    "generated-files",
    "platform",
    "fix",
    "update",
    "shellcheck",
    "timeout-minutes",
    "require-commit-hash",
    "require-permissions",
    "require-checkout-before-local-action",
    "require-expression-wrapping",
    "check-falsy-ternary",
    "check-workflow-run-names",
    "require-shell",
    "max-run-lines",
];

const SELF_HOSTED_RUNNER_KEYS: &[&str] = &["labels", "strict-labels", "providers"];
const FIX_CONFIG_KEYS: &[&str] = &["rules"];
const PATH_CONFIG_KEYS: &[&str] = &["ignore"];
const LEGACY_TIMEOUT_MINUTES_KEYS: &[&str] = &["required", "max"];

/// The keys and the values of a mapping (`mappingPairs`). Other nodes have none.
pub(crate) fn mapping_pairs(n: &Node) -> impl Iterator<Item = (&Node, &Node)> {
    let content: &[jactionlint_yaml::NodeRef] = if n.kind == Kind::Mapping { &n.content } else { &[] };
    content.chunks(2).filter(|p| p.len() == 2).map(|p| (&*p[0], &*p[1]))
}

fn unknown_key_error(k: &Node, place: &str, allowed: &[&str]) -> String {
    let msg = format!("unknown key {} in {place} at line {}, column {}", go_quote(&k.value), k.line, k.column);
    if let Some(s) = did_you_mean(&k.value, allowed) {
        return format!("{msg}. did you mean {}?", go_quote(s));
    }
    let mut sorted = allowed.to_vec();
    sorted.sort_unstable();
    format!("{msg}. available keys are {}", quotes(&sorted))
}

fn check_keys(n: &Node, place: &str, allowed: &[&str]) -> Result<(), String> {
    for (k, _) in mapping_pairs(n) {
        if !allowed.contains(&k.value.as_str()) {
            return Err(unknown_key_error(k, place, allowed));
        }
    }
    Ok(())
}

fn check_items(v: &Node, place: &str, allowed: &[&str]) -> Result<(), String> {
    if v.kind == Kind::Sequence {
        for item in &v.content {
            check_keys(item, place, allowed)?;
        }
    }
    Ok(())
}

/// `validateConfigKeys`: the unknown keys of the configuration. Values of a wrong type are left to the decoder. `doc`
/// knows the anchors of the recursive aliases of the document.
pub(crate) fn validate_config_keys(root: &Node, doc: &Ctor) -> Result<(), String> {
    for (k, v) in mapping_pairs(root) {
        if !CONFIG_TOP_KEYS.contains(&k.value.as_str()) {
            return Err(unknown_key_error(k, "the configuration", CONFIG_TOP_KEYS));
        }
        match k.value.as_str() {
            "self-hosted-runner" => check_keys(v, "\"self-hosted-runner\"", SELF_HOSTED_RUNNER_KEYS)?,
            "fix" => {
                check_keys(v, "\"fix\"", FIX_CONFIG_KEYS)?;
                for (_, fv) in mapping_pairs(v) {
                    // The aliases are resolved by the YAML layer, but for one inside the node of its own anchor, which
                    // v2 resolves here, and whose value as an item is its name
                    let target = doc.alias_target(fv);
                    for id in &target.as_deref().unwrap_or(fv).content {
                        let value = if id.kind == Kind::Alias { &id.alias } else { &id.value };
                        if lookup_rule(value).is_none() {
                            return Err(format!(
                                "unknown rule ID {} in \"fix.rules\" at line {}, column {}{}",
                                go_quote(value),
                                id.line,
                                id.column,
                                suggest_rule_id(value)
                            ));
                        }
                    }
                }
            }
            "update" => check_keys(v, "\"update\"", crate::update::UPDATE_CONFIG_KEYS)?,
            "online-options" => check_keys(v, "\"online-options\"", crate::online::ONLINE_OPTIONS_KEYS)?,
            "shellcheck" => check_keys(v, "\"shellcheck\"", crate::shellcheck::SHELLCHECK_CONFIG_KEYS)?,
            "timeout-minutes" => check_keys(v, "\"timeout-minutes\"", LEGACY_TIMEOUT_MINUTES_KEYS)?,
            "paths" => {
                for (_, pc) in mapping_pairs(v) {
                    check_keys(pc, "\"paths\"", PATH_CONFIG_KEYS)?;
                }
            }
            "ignores" => check_items(v, "\"ignores\"", crate::ignores::CONFIG_IGNORE_KEYS)?,
            "required-actions" => check_items(v, "\"required-actions\"", crate::required::REQUIRED_ACTION_KEYS)?,
            "required-checks" => check_items(v, "\"required-checks\"", crate::required::REQUIRED_CHECK_KEYS)?,
            "rules" => {
                for (rk, rv) in mapping_pairs(v) {
                    let Some(info) = lookup_rule(&rk.value) else {
                        return Err(format!(
                            "unknown rule ID {} in \"rules\" at line {}, column {}{}",
                            go_quote(&rk.value),
                            rk.line,
                            rk.column,
                            suggest_rule_id(&rk.value)
                        ));
                    };
                    let mut allowed = vec!["level"];
                    allowed.extend(info.options.iter().map(|o| o.name));
                    check_keys(rv, &format!("the options of rule {}", go_quote(&rk.value)), &allowed)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `presentKeys`: the keys written in the file. The nested keys which merging needs are joined with dots.
pub(crate) fn present_keys(root: &Node) -> BTreeSet<String> {
    let mut ret = BTreeSet::new();
    for (k, v) in mapping_pairs(root) {
        ret.insert(k.value.clone());
        if matches!(k.value.as_str(), "fix" | "update" | "shellcheck" | "self-hosted-runner") {
            for (c, _) in mapping_pairs(v) {
                ret.insert(format!("{}.{}", k.value, c.value));
            }
        }
    }
    ret
}

/// `suggestRuleID`: the hint after an unknown rule ID, with the leading ". ".
pub fn suggest_rule_id(id: &str) -> String {
    if let Some(rr) = lookup_renamed(id) {
        if !rr.option.is_empty() {
            return format!(
                ". the rule ID {} was merged into {} before 2.0: its findings are the ones of {} with the option {}, which the pedantic profile turns on. write \"rules: {{{}: {{{}: true}}}}\" to turn them on",
                go_quote(id),
                go_quote(rr.id),
                go_quote(rr.id),
                go_quote(rr.option),
                rr.id,
                rr.option
            );
        }
        return format!(
            ". the rule ID {} was merged into {} before 2.0. use {}",
            go_quote(id),
            go_quote(rr.id),
            go_quote(rr.id)
        );
    }
    let ids: Vec<&str> = rules().iter().map(|r| r.id).collect();
    match did_you_mean(id, &ids) {
        Some(s) => format!(". did you mean {}? see https://jactionlint.jdx.dev/rules for all rule IDs", go_quote(s)),
        None => ". see https://jactionlint.jdx.dev/rules for all rule IDs".to_string(),
    }
}

fn suggest_option(name: &str, info: &RuleInfo) -> String {
    let names: Vec<&str> = info.options.iter().map(|o| o.name).collect();
    if names.is_empty() {
        return ". the rule has no option".to_string();
    }
    match did_you_mean(name, &names) {
        Some(s) => format!(". did you mean {}?", go_quote(s)),
        None => format!(". available options are {}", quotes(&names)),
    }
}

/// `didYouMean`: the candidate most similar to the word, when it is similar enough to be a plausible typo.
pub fn did_you_mean<'a>(word: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let word = word.to_lowercase();
    let mut best: Option<(&str, usize)> = None;
    for c in candidates {
        let lc = c.to_lowercase();
        let mut d = edit_distance(&word, &lc);
        if word.len() >= 3 && lc.starts_with(&word) {
            d = 1; // an abbreviation of the key
        }
        let l = word.len().max(c.len());
        let limit = if l >= 10 { l / 4 } else { 2 };
        if d > limit {
            continue;
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((c, d));
        }
    }
    best.map(|(c, _)| c)
}

/// `editDistance`: the Damerau-Levenshtein distance (optimal string alignment) of two strings, by characters.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let ra: Vec<char> = a.chars().collect();
    let rb: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; rb.len() + 1]; ra.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=ra.len() {
        for j in 1..=rb.len() {
            let cost = usize::from(ra[i - 1] != rb[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && ra[i - 1] == rb[j - 2] && ra[i - 2] == rb[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[ra.len()][rb.len()]
}

/// `pedanticOptionSummary`: the summary of the "pedantic" option of the audits with pedantic checks.
pub const PEDANTIC_OPTION_SUMMARY: &str =
    "Also report the pedantic checks, which are noisier. Unset, they run under the pedantic profile.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn did_you_mean_like_go() {
        assert_eq!(did_you_mean("profle", CONFIG_TOP_KEYS), Some("profile"));
        assert_eq!(did_you_mean("selfhosted-runner", CONFIG_TOP_KEYS), Some("self-hosted-runner"));
        assert_eq!(did_you_mean("xyz", CONFIG_TOP_KEYS), None);
        assert_eq!(edit_distance("ab", "ba"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }
}
