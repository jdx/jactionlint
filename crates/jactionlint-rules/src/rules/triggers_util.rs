//! What the rules of the triggers family share which is not shared support (docs/rust-port.md, "The families of
//! rules").

use std::sync::OnceLock;

use jactionlint_config::Config;
use jactionlint_workflow::ast::{WebhookEventFilter, go_space};

use crate::rule::RuleBase;

/// `rule.Config().RuleEnabled(id)`: v2 calls it on a nil configuration too, which behaves as the default one.
pub(crate) fn rule_enabled(base: &RuleBase, id: &str) -> bool {
    config_rule_enabled(base.config(), id)
}

/// The configuration, or the default one for none: v2 calls the methods of `*Config` on nil, which behaves so.
pub(crate) fn config_or_default(c: Option<&Config>) -> &Config {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    c.unwrap_or_else(|| DEFAULT.get_or_init(Config::default))
}

/// `RuleEnabled` of a configuration which may be nil, as a factory calls it on `env.config`.
pub(crate) fn config_rule_enabled(c: Option<&Config>, id: &str) -> bool {
    config_or_default(c).rule_enabled(id)
}

/// `IsEmpty` of a filter which may be missing.
pub(crate) fn filter_is_empty(f: Option<&WebhookEventFilter>) -> bool {
    f.is_none_or(WebhookEventFilter::is_empty)
}

/// `tagFilterMatches` (rule_cache_poisoning.go): the `tags` filter of a push event lets a pushed tag through. A
/// filter of negative patterns only (`tags: ['!**']`) matches nothing: GitHub needs a positive pattern in the list,
/// and the last pattern that matches decides, so a list that ends with `!**` excludes every tag.
pub(crate) fn tag_filter_matches(f: Option<&WebhookEventFilter>) -> bool {
    let Some(f) = f.filter(|f| !f.is_empty()) else { return false };
    if !f.values.iter().any(|v| !v.value.trim_matches(go_space).starts_with('!')) {
        return false;
    }
    f.values.last().is_none_or(|last| last.value.trim_matches(go_space) != "!**")
}
