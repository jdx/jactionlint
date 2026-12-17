//! `--select` and `--list-rules` (select.go): running only some rules, and the list of every rule ID.

use std::collections::BTreeSet;

use jactionlint_core::Severity;
use jactionlint_core::gofmt::go_quote;

use crate::config::{Config, RuleConfig};
use crate::gojson::{self, Json};
use crate::rules::suggest_rule_id;
use crate::{lookup_rule, rules};

/// `parseSelect`: checks the rule IDs of `--select` (each value may be a comma separated list already split by the
/// caller) and returns them as a set. An unknown ID is an error which suggests the closest one.
pub fn parse_select<S: AsRef<str>>(ids: &[S]) -> Result<BTreeSet<String>, String> {
    let mut sel = BTreeSet::new();
    for id in ids {
        let id = id.as_ref().trim();
        if id.is_empty() {
            continue;
        }
        if lookup_rule(id).is_none() {
            return Err(format!("unknown rule ID {} in --select{}", go_quote(id), suggest_rule_id(id)));
        }
        sel.insert(id.to_string());
    }
    if sel.is_empty() {
        return Err("--select lists no rule ID".to_string());
    }
    Ok(sel)
}

/// `selectRules`: the configuration which runs only the selected rules. Every other rule is off, a selected rule
/// which the configuration turns off runs at its default level, and a selected rule which the configuration sets to a
/// level keeps it. The options of the rules and the rest of the configuration are kept.
pub fn select_rules(cfg: Option<&Config>, sel: &BTreeSet<String>) -> Config {
    let base = Config::default();
    let cfg = cfg.unwrap_or(&base);
    let mut c = cfg.clone();
    c.rules = Default::default();
    for info in rules() {
        let options = cfg.rules.get(info.id).map(|rc| rc.options.clone()).unwrap_or_default();
        let rc = if !sel.contains(info.id) {
            RuleConfig::with_level(Severity::Off)
        } else {
            let level = match cfg.rule_level(info.id) {
                Severity::Off => info.default_level,
                l => l,
            };
            let mut rc = RuleConfig::with_level(level);
            rc.options = options;
            rc
        };
        c.rules.insert(info.id.to_string(), rc);
    }
    c
}

/// One rule of `--list-rules --format json` (`ruleListEntry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleListEntry {
    pub id: &'static str,
    pub group: &'static str,
    /// The first profile which runs the rule, "online" for a rule which needs --online, "opt-in" for a rule which
    /// runs only when the configuration turns it on.
    pub profile: &'static str,
    pub default_level: &'static str,
    pub online: bool,
    pub fixable: bool,
    pub summary: &'static str,
    pub doc_url: String,
}

impl RuleListEntry {
    fn to_json(&self) -> Json {
        Json::Object(vec![
            ("id".into(), Json::str(self.id)),
            ("group".into(), Json::str(self.group)),
            ("profile".into(), Json::str(self.profile)),
            ("default_level".into(), Json::str(self.default_level)),
            ("online".into(), Json::Bool(self.online)),
            ("fixable".into(), Json::Bool(self.fixable)),
            ("summary".into(), Json::str(self.summary)),
            ("doc_url".into(), Json::str(self.doc_url.clone())),
        ])
    }
}

/// `ruleList`: every rule, sorted by ID.
pub fn rule_list() -> Vec<RuleListEntry> {
    rules()
        .iter()
        .map(|r| RuleListEntry {
            id: r.id,
            group: r.group.as_str(),
            profile: r.listed_profile(),
            default_level: r.default_level.as_str(),
            online: r.online,
            fixable: r.fixable,
            summary: r.summary,
            doc_url: r.doc_url(),
        })
        .collect()
}

/// `writeRuleList`: the output of `--list-rules` for the format: an aligned table for text (and oneline or no
/// format), a JSON array for json, one JSON object per line for jsonl. Other formats are a usage error, whose message
/// is returned.
pub fn rule_list_output(format: &str) -> Result<String, String> {
    let list = rule_list();
    // encodeJSON: json.NewEncoder with its defaults, which escape HTML
    let opts = gojson::Options { escape_html: true, indent: None };
    match format {
        "" | "text" | "oneline" => {}
        "json" => return Ok(gojson::encode(&Json::Array(list.iter().map(RuleListEntry::to_json).collect()), opts)),
        "jsonl" => return Ok(list.iter().map(|e| gojson::encode(&e.to_json(), opts)).collect()),
        _ => return Err(format!("--list-rules supports --format text, json and jsonl, not {}", go_quote(format))),
    }
    let width = |s: &str| s.chars().count();
    let (mut id_w, mut grp_w, mut pro_w) = (width("RULE"), width("GROUP"), width("PROFILE"));
    for e in &list {
        id_w = id_w.max(width(e.id));
        grp_w = grp_w.max(e.group.len());
        pro_w = pro_w.max(e.profile.len());
    }
    let pad = |s: &str, w: usize| format!("{s}{}", " ".repeat(w.saturating_sub(width(s))));
    let mut out = String::new();
    let mut row = |id: &str, grp: &str, pro: &str, lvl: &str, sum: &str| {
        out.push_str(&format!("{}  {}  {}  {}  {sum}\n", pad(id, id_w), pad(grp, grp_w), pad(pro, pro_w), pad(lvl, 5)));
    };
    row("RULE", "GROUP", "PROFILE", "LEVEL", "SUMMARY");
    for e in &list {
        row(e.id, e.group, e.profile, e.default_level, e.summary);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_config;

    #[test]
    fn parse_select_like_go() {
        let sel = parse_select(&["missing-timeout", " unpinned-uses ", ""]).unwrap();
        assert_eq!(sel.into_iter().collect::<Vec<_>>(), ["missing-timeout", "unpinned-uses"]);
        let e = parse_select(&["missing-timout"]).unwrap_err();
        assert!(e.starts_with("unknown rule ID \"missing-timout\" in --select"), "{e}");
        assert!(e.contains("did you mean \"missing-timeout\"?"), "{e}");
        assert_eq!(parse_select(&[""]).unwrap_err(), "--select lists no rule ID");
    }

    #[test]
    fn select_rules_like_go() {
        let sel = parse_select(&["missing-timeout", "unpinned-uses", "anonymous-definition", "max-run-lines"]).unwrap();
        let cfg = parse_config(
            b"rules:\n  missing-timeout: off\n  unpinned-uses: warn\n  max-run-lines: {level: off, max: 7}\n  concurrency-limits: error\n",
        )
        .unwrap();
        let c = select_rules(Some(&cfg), &sel);
        // the command line wins over an "off" of the config
        assert_eq!(c.rule_level("missing-timeout"), lookup_rule("missing-timeout").unwrap().default_level);
        // a level of the config stays
        assert_eq!(c.rule_level("unpinned-uses"), Severity::Warn);
        // a rule which the profile does not enable runs
        assert_eq!(c.rule_level("anonymous-definition"), lookup_rule("anonymous-definition").unwrap().default_level);
        // the options stay
        assert_eq!(c.rule_option_int("max-run-lines", "max"), Some(7));
        assert_eq!(c.rule_level("concurrency-limits"), Severity::Off);
        assert_eq!(c.rule_level("unused-needs"), Severity::Off);
        // without a configuration
        let c = select_rules(None, &sel);
        assert_eq!(c.rule_level("unpinned-uses"), lookup_rule("unpinned-uses").unwrap().default_level);
        assert_eq!(c.rule_level("concurrency-limits"), Severity::Off);
    }

    #[test]
    fn list_rules_like_go() {
        let text = rule_list_output("").unwrap();
        let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        assert_eq!(lines.len(), rules().len() + 1);
        assert!(lines[0].starts_with("RULE") && lines[0].contains("SUMMARY"));
        let found = lines.iter().find(|l| l.starts_with("unpinned-uses ")).unwrap();
        assert!(found.contains("policy") && found.contains("default") && found.contains("error"), "{found}");
        assert_eq!(rule_list_output("oneline").unwrap(), text);

        let json = rule_list_output("json").unwrap();
        assert!(json.starts_with("[{\"id\":") && json.ends_with("}]\n"));
        let profiles: Vec<_> = rule_list().into_iter().map(|e| (e.id, e.profile)).collect();
        let profile = |id: &str| profiles.iter().find(|(i, _)| *i == id).unwrap().1;
        assert_eq!(profile("archived-uses"), "online");
        assert_eq!(profile("forbidden-uses"), "opt-in");
        assert_eq!(profile("anonymous-definition"), "pedantic");
        assert_eq!(profile("unpinned-uses"), "default");
        assert_eq!(rule_list_output("jsonl").unwrap().lines().count(), rules().len());

        assert_eq!(
            rule_list_output("sarif").unwrap_err(),
            "--list-rules supports --format text, json and jsonl, not \"sarif\""
        );
    }
}
