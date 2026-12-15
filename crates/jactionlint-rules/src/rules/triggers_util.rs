//! What the rules of the triggers family share which is not shared support (docs/rust-port.md, "The families of
//! rules").

use std::sync::OnceLock;

use jactionlint_config::Config;
use jactionlint_workflow::ast::{WebhookEventFilter, go_space};

use crate::rule::RuleBase;

/// `rule.Config().RuleEnabled(id)`: v2 calls it on a nil configuration too, which behaves as the default one.
pub(crate) fn rule_enabled(base: &RuleBase, id: &str) -> bool {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    base.config().unwrap_or_else(|| DEFAULT.get_or_init(Config::default)).rule_enabled(id)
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
