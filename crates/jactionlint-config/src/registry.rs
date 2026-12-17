//! The port of the metadata in rule_registry.go: what each rule ID is, independent of the code which reports it.
//!
//! The table itself is in `rule_table.rs`, which `TestRustRuleTable` in rust_rule_table_test.go writes from the
//! rules of v2 and checks while v2 exists. The rules of `jactionlint-rules` attach to these IDs.

use jactionlint_core::Severity;
use jactionlint_core::gofmt::go_quote;

/// The category of a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuleGroup {
    Correctness,
    Security,
    Policy,
    Style,
}

impl RuleGroup {
    pub fn as_str(self) -> &'static str {
        match self {
            RuleGroup::Correctness => "correctness",
            RuleGroup::Security => "security",
            RuleGroup::Policy => "policy",
            RuleGroup::Style => "style",
        }
    }
}

/// A set of rules: each profile includes the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    Correctness,
    Default,
    Pedantic,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Correctness => "correctness",
            Profile::Default => "default",
            Profile::Pedantic => "pedantic",
        }
    }

    /// Whether this profile runs the rules of `other`.
    pub fn includes(self, other: Profile) -> bool {
        self >= other
    }

    /// `ParseProfile`: "correctness", "default" or "pedantic".
    pub fn parse(s: &str) -> Result<Profile, String> {
        match s {
            "correctness" => Ok(Profile::Correctness),
            "default" => Ok(Profile::Default),
            "pedantic" => Ok(Profile::Pedantic),
            _ => Err(format!(
                "invalid profile {}. available profiles are \"correctness\", \"default\" and \"pedantic\"",
                go_quote(s)
            )),
        }
    }

    /// `parseConfigProfile`: the value of "profile" in a config file, which also accepts the retired names "strict"
    /// and "all" for "pedantic". The second value is the deprecation message of a retired name.
    pub fn parse_config(s: &str) -> Result<(Profile, Option<String>), String> {
        if s == DEPRECATED_PROFILE_STRICT || s == DEPRECATED_PROFILE_ALL {
            return Ok((
                Profile::Pedantic,
                Some(format!(
                    "\"profile: {s}\" is deprecated and will be removed in a future version. it means \"profile: pedantic\" now. the profiles are now \"correctness\" (what actionlint checks), \"default\" and \"pedantic\""
                )),
            ));
        }
        Profile::parse(s).map(|p| (p, None))
    }
}

/// The names of the profiles of the first v2 releases which still work, for [`Profile::Pedantic`].
pub const DEPRECATED_PROFILE_STRICT: &str = "strict";
pub const DEPRECATED_PROFILE_ALL: &str = "all";

/// The type of the value of a rule option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionKind {
    /// A non-negative integer
    Int,
    /// A non-negative number
    Number,
    Bool,
    /// A mapping from strings to strings
    StringMap,
    /// A list of strings
    Strings,
}

/// The value of an option when the configuration does not set it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptionDefault {
    /// The rule does nothing until the option is set
    None,
    Int(i64),
    Number(f64),
    Bool(bool),
    Strings(&'static [&'static str]),
    StringMap(&'static [(&'static str, &'static str)]),
}

/// An option of a rule in the `rules` mapping of the configuration.
#[derive(Debug)]
pub struct RuleOption {
    pub name: &'static str,
    pub kind: OptionKind,
    pub default: OptionDefault,
    pub summary: &'static str,
    /// The smallest value of an int option, when it is not 0
    pub min: i64,
    /// Whether v2 checks the value further than its kind (its `Validate`); the configuration port does the same
    /// checks.
    pub validated: bool,
}

/// The metadata of a rule ID. IDs are stable: they are never renamed or reused.
#[derive(Debug)]
pub struct RuleInfo {
    pub id: &'static str,
    pub group: RuleGroup,
    pub summary: &'static str,
    pub default_level: Severity,
    /// The first profile which runs the rule; `None` when only the configuration turns it on
    pub profile: Option<Profile>,
    /// Whether the rule needs the GitHub API
    pub online: bool,
    /// Whether the rule runs only when the `rules` of the configuration has an entry for it
    pub opt_in: bool,
    /// Whether the rule can attach a fix to its findings
    pub fixable: bool,
    pub docs_anchor: &'static str,
    pub options: &'static [RuleOption],
}

impl RuleInfo {
    /// The URL of the documentation of the rule.
    pub fn doc_url(&self) -> String {
        rule_doc_url(self.id)
    }

    pub fn option(&self, name: &str) -> Option<&'static RuleOption> {
        self.options.iter().find(|o| o.name == name)
    }

    /// The PROFILE column of `--list-rules`: the first profile which runs the rule, `online` for a rule which needs
    /// the online checks and `opt-in` for one which runs only when the configuration turns it on.
    pub fn listed_profile(&self) -> &'static str {
        match self.profile {
            _ if self.online => "online",
            Some(p) => p.as_str(),
            None => "opt-in",
        }
    }
}

/// A retired rule ID and the rule which reports its findings now.
#[derive(Debug)]
pub struct RenamedRule {
    pub old: &'static str,
    pub id: &'static str,
    /// The option of `id` which turns the findings on, or empty when `id` reports them always
    pub option: &'static str,
}

impl RenamedRule {
    /// `renamedMessage`: the deprecation warning about the use of a retired rule ID in an ignore.
    pub fn renamed_message(&self) -> String {
        let (old, id) = (go_quote(self.old), go_quote(self.id));
        let mut msg = format!(
            "the rule ID {old} was merged into {id} before 2.0. the ignore still works and covers only the findings that the old rule reported; {id} would ignore every finding of {id}"
        );
        if !self.option.is_empty() {
            msg.push_str(&format!(
                ". to stop reporting them instead, set \"rules: {{{}: {{{}: false}}}}\"",
                self.id, self.option
            ));
        }
        msg
    }
}

/// The URL of the documentation of the rule with the given ID.
pub fn rule_doc_url(id: &str) -> String {
    format!("https://jactionlint.jdx.dev/rules#{id}")
}

/// Every rule, sorted by ID.
pub fn rules() -> &'static [RuleInfo] {
    crate::rule_table::RULES
}

/// The rule with the given ID.
pub fn lookup_rule(id: &str) -> Option<&'static RuleInfo> {
    let rules = rules();
    rules.binary_search_by(|r| r.id.cmp(id)).ok().map(|i| &rules[i])
}

/// The retired rule IDs, sorted by the old ID.
pub fn renamed_rules() -> &'static [RenamedRule] {
    crate::rule_table::RENAMED_RULES
}

/// The retired ID `old`, if it is one.
pub fn lookup_renamed(old: &str) -> Option<&'static RenamedRule> {
    renamed_rules().iter().find(|r| r.old == old)
}

/// `DefaultMaxRunLines`: the maximum number of lines of a `run:` script which max-run-lines allows when a profile turns
/// it on without the "max" option.
pub const DEFAULT_MAX_RUN_LINES: i64 = 100;

/// `legacyRuleOrder`: the order in which the rules which existed before the rules registered themselves are applied.
/// The order decides which of two errors at the same position comes first, so it is frozen. Other rules run after
/// them, sorted by name (see [`rule_factory_order`]).
pub const LEGACY_RULE_ORDER: &[&str] = &[
    "matrix",
    "credentials",
    "shell-name",
    "run-policy",
    "runner-label",
    "events",
    "workflow-run",
    "job-needs",
    "parallel-steps",
    "action",
    "local-action-checkout",
    "env-var",
    "id",
    "glob",
    "permissions",
    "timeout-check",
    "require-permissions",
    "workflow-call",
    "expression",
    "deprecated-commands",
    "if-cond",
    "required-actions",
    "shellcheck",
    "pyflakes",
];

/// The order in which the rule implementations (by the name of the factory, the `Kind` of their errors) run
/// (`registerRuleFactory`): the legacy order, then by name.
pub fn rule_factory_order(a: &str, b: &str) -> std::cmp::Ordering {
    let rank = |n: &str| LEGACY_RULE_ORDER.iter().position(|x| *x == n).unwrap_or(LEGACY_RULE_ORDER.len());
    rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_unique() {
        assert!(rules().windows(2).all(|w| w[0].id < w[1].id));
        assert!(renamed_rules().windows(2).all(|w| w[0].old < w[1].old));
        for r in renamed_rules() {
            assert!(lookup_rule(r.old).is_none(), "{} is retired", r.old);
            let to = lookup_rule(r.id).unwrap_or_else(|| panic!("{} renames to an unknown rule", r.old));
            assert!(r.option.is_empty() || to.option(r.option).is_some(), "{}", r.old);
        }
    }

    #[test]
    fn profiles() {
        assert_eq!(Profile::parse("pedantic"), Ok(Profile::Pedantic));
        assert_eq!(
            Profile::parse("x").unwrap_err(),
            "invalid profile \"x\". available profiles are \"correctness\", \"default\" and \"pedantic\""
        );
        let (p, dep) = Profile::parse_config("strict").unwrap();
        assert_eq!(p, Profile::Pedantic);
        assert!(dep.unwrap().starts_with("\"profile: strict\" is deprecated"));
    }

    #[test]
    fn renamed() {
        let r = lookup_renamed("misfeature-custom-shell").unwrap();
        assert_eq!(
            r.renamed_message(),
            "the rule ID \"misfeature-custom-shell\" was merged into \"misfeature\" before 2.0. the ignore still works and covers only the findings that the old rule reported; \"misfeature\" would ignore every finding of \"misfeature\". to stop reporting them instead, set \"rules: {misfeature: {pedantic: false}}\""
        );
        assert_eq!(rule_factory_order("matrix", "aaa"), std::cmp::Ordering::Less);
        assert_eq!(rule_factory_order("zzz", "aaa"), std::cmp::Ordering::Greater);
    }

    #[test]
    fn lookup() {
        let r = lookup_rule("action-release-cooldown").unwrap();
        assert_eq!(r.listed_profile(), "online");
        assert_eq!(r.doc_url(), "https://jactionlint.jdx.dev/rules#action-release-cooldown");
        assert!(lookup_rule("no-such-rule").is_none());
    }
}
