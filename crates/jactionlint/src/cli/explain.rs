//! The port of explain.go: `--explain RULE`.

use std::fmt::Write as _;
use std::sync::LazyLock;

use jactionlint_config::registry::{OptionDefault, OptionKind, Profile, RuleInfo, lookup_renamed, lookup_rule};
use jactionlint_config::rules::suggest_rule_id;
use jactionlint_core::gofmt::{go_format_float, go_quote};
use regex::Regex;

use crate::linter::LintError;

/// `checksDoc`: docs/checks.md, which describes every check with examples. `--explain` prints the section of a rule
/// from it, so offline use and coding agents get the documentation of the installed version. A published crate cannot
/// include a file outside itself, so the crate has a copy, which a test keeps equal to docs/checks.md.
const CHECKS_DOC: &str = include_str!("../checks.md");

/// `reAnchorLine`. Go's `\s` is ASCII only.
static RE_ANCHOR_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^<a id="([^"]+)"></a>[\t\n\f\r ]*$"#).unwrap());

/// `checksSection`: the section of docs/checks.md which starts at the anchor, as Markdown: from its heading to the
/// next heading of the same level. It is empty when there is no such anchor.
fn checks_section(doc: &str, anchor: &str) -> String {
    let doc = doc.replace("\r\n", "\n"); // a Windows checkout can have CRLF
    let lines: Vec<&str> = doc.split('\n').collect();
    let Some(mut start) =
        lines.iter().position(|l| RE_ANCHOR_LINE.captures(l).is_some_and(|m| &m[1] == anchor)).map(|i| i + 1)
    else {
        return String::new();
    };
    // A section can have several anchors in a row
    while start < lines.len() && RE_ANCHOR_LINE.is_match(lines[start]) {
        start += 1;
    }
    let mut end = lines.len();
    let mut seen_heading = false;
    let mut in_fence = false;
    for (i, l) in lines.iter().enumerate().skip(start) {
        if l.starts_with("```") {
            in_fence = !in_fence;
        }
        if in_fence {
            continue;
        }
        if RE_ANCHOR_LINE.is_match(l) {
            end = i;
            break;
        }
        if l.starts_with("## ") || l.starts_with("# ") {
            if seen_heading {
                end = i;
                break;
            }
            seen_heading = true;
        }
    }
    // The comments for the tools which check the document are noise in a terminal
    let mut kept = Vec::new();
    in_fence = false;
    for l in &lines[start..end] {
        if l.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && l.starts_with("<!--") && l.trim().ends_with("-->") {
            continue;
        }
        kept.push(*l);
    }
    kept.join("\n").trim().to_string()
}

/// `fixNeeds`: what a rule that can fix its findings needs before it does for all of them, for `--explain`. It is what
/// the reasons of `Error.no_fix` (option-required, online-required) say for the finding; the rest of the cases (a shape
/// of the source that is not edited, an edit that may change behavior, a decision of a person) depend on the finding.
fn fix_needs(id: &str) -> Option<&'static str> {
    Some(match id {
        "missing-timeout" => "the option default-minutes (jactionlint does not choose a timeout)",
        "dependabot-cooldown" => "the option default-days (jactionlint does not choose a number of days)",
        "mutable-runner-label" => {
            "the option pin, an entry for each label that --fix may replace (jactionlint does not choose an image)"
        }
        "unpinned-uses" => "--online, to resolve the tag of an action to its commit",
        "missing-version-comment" => "--online, to read the tags of the repository",
        "unpinned-images" => {
            "--online, to resolve the tag of an image to its digest, and --fix=unsafe, because the image behind a tag moves"
        }
        _ => return None,
    })
}

/// `docsBase`: where the documents of the version are published.
const DOCS_BASE: &str = "https://jactionlint.jdx.dev/";

/// The `%s` of a `RuleOptionKind`.
fn option_kind_str(k: OptionKind) -> &'static str {
    match k {
        OptionKind::Int => "int",
        OptionKind::Number => "number",
        OptionKind::Bool => "bool",
        OptionKind::StringMap => "string-map",
        OptionKind::Strings => "strings",
    }
}

/// The `%v` of the default of an option (an `any` holding an int, a float64, a bool, a []string or a
/// map[string]string), or `None` when it is nil.
fn option_default_str(d: &OptionDefault) -> Option<String> {
    Some(match d {
        OptionDefault::None => return None,
        OptionDefault::Int(i) => i.to_string(),
        OptionDefault::Number(f) => go_format_float(*f),
        OptionDefault::Bool(b) => b.to_string(),
        OptionDefault::Strings(ss) => format!("[{}]", ss.join(" ")),
        OptionDefault::StringMap(m) => {
            // fmt prints the keys of a map sorted
            let mut kv: Vec<_> = m.to_vec();
            kv.sort();
            let kv: Vec<String> = kv.iter().map(|(k, v)| format!("{k}:{v}")).collect();
            format!("map[{}]", kv.join(" "))
        }
    })
}

/// `explainRule`: the documentation of the rule, for stdout: what it says in the registry (summary, group, profile,
/// level, options, fixes), where the documentation is and the section of the checks document.
pub fn explain_rule(id: &str) -> Result<String, LintError> {
    let Some(info) = lookup_rule(id) else {
        if let Some(rr) = lookup_renamed(id) {
            return Err(LintError::usage(format!(
                "the rule ID {} was merged into {} before 2.0. use --explain {}",
                go_quote(id),
                go_quote(rr.id),
                rr.id
            )));
        }
        return Err(LintError::usage(format!("unknown rule ID {} in --explain{}", go_quote(id), suggest_rule_id(id))));
    };
    let mut b = String::new();
    let level = info.default_level.as_str();
    let _ = write!(b, "{}\n{}\n\n", info.id, "=".repeat(info.id.len()));
    let _ = write!(b, "{}\n\n", info.summary);
    let _ = writeln!(b, "Group:          {}", info.group.as_str());
    let _ = writeln!(b, "Profile:        {}", explain_profile(info));
    let _ = writeln!(b, "Default level:  {level}");
    if info.fixable {
        b.push_str("Fix:            yes. --fix applies the safe fixes; a fix which may change the behavior of the workflow needs --fix=unsafe\n");
    } else {
        b.push_str("Fix:            no\n");
    }
    if let Some(n) = fix_needs(info.id) {
        let _ = writeln!(
            b,
            "Fix needs:      {n}. Without it a finding says why it has no fix (no_fix of json, noFixCode of sarif, --show-fix-status)"
        );
    }
    let _ = writeln!(b, "Rules page:     {}", info.doc_url());
    if !info.docs_anchor.is_empty() {
        let _ = writeln!(b, "Details:        {DOCS_BASE}checks#{}", info.docs_anchor);
    }
    b.push_str("\nConfiguration (.github/jactionlint.yaml):\n");
    let _ = writeln!(b, "  rules:\n    {}: {level}    # error, warn, info or off", info.id);
    let _ = writeln!(b, "\nIgnore a finding with a comment above the line:\n  # jactionlint ignore={}", info.id);
    if !info.options.is_empty() {
        b.push_str("\nOptions (in \"rules\"):\n");
        for o in info.options {
            let def = match option_default_str(&o.default) {
                Some(d) => format!("default {d}"),
                None => "no default".to_string(),
            };
            let _ = writeln!(b, "  {} ({}, {def})\n      {}", o.name, option_kind_str(o.kind), o.summary);
        }
    }
    if !info.docs_anchor.is_empty() {
        let sec = checks_section(CHECKS_DOC, info.docs_anchor);
        if !sec.is_empty() {
            b.push_str("\n---\n\n");
            b.push_str(&sec);
            b.push('\n');
        }
    }
    Ok(b)
}

/// `explainProfile`.
fn explain_profile(r: &RuleInfo) -> &'static str {
    match r.profile {
        _ if r.online => "only with --online (independent of the profile)",
        None => "none: it runs only when the configuration turns it on",
        Some(Profile::Correctness) => "correctness (so also default and pedantic)",
        Some(Profile::Default) => "default (so also pedantic)",
        Some(p) => p.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_checks_doc_is_docs_checks_md() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/checks.md");
        let doc = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("could not read {path}: {e}"));
        assert!(
            doc == CHECKS_DOC,
            "crates/jactionlint/src/checks.md differs from docs/checks.md: copy docs/checks.md to crates/jactionlint/src/checks.md"
        );
    }

    /// `TestEveryRuleCanBeExplained`: every rule is explained, and the section of docs/checks.md of its anchor is in
    /// the output.
    #[test]
    fn every_rule_can_be_explained() {
        let mut errors = vec![];
        for r in jactionlint_config::registry::rules() {
            let out = match explain_rule(r.id) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(format!("{}: {}", r.id, e.message));
                    continue;
                }
            };
            if r.docs_anchor.is_empty() {
                continue;
            }
            let sec = checks_section(CHECKS_DOC, r.docs_anchor);
            if sec.is_empty() {
                errors.push(format!("{}: docs/checks.md has no section <a id={:?}>", r.id, r.docs_anchor));
                continue;
            }
            if sec.starts_with("<a id=\"") {
                errors.push(format!("{}: the section starts with another anchor", r.id));
            }
            if !out.contains(sec.split('\n').next().unwrap()) {
                errors.push(format!("{}: the section is not in the output", r.id));
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("\n"));
    }

    #[test]
    fn explain_known_rule() {
        let s = explain_rule("max-run-lines").unwrap();
        assert!(s.starts_with("max-run-lines\n=============\n\nA run: script has more lines than allowed.\n\n"), "{s}");
        assert!(s.contains("Profile:        pedantic\n"), "{s}");
        assert!(
            s.contains("  max (int, default 100)\n      The maximum number of non-blank lines of a run: script.\n"),
            "{s}"
        );
        assert!(s.contains("Details:        https://jactionlint.jdx.dev/checks#check-run-policy\n"), "{s}");
        assert!(s.contains("\n---\n\n"), "{s}");
        assert!(s.ends_with('\n'));
    }

    #[test]
    fn explain_fix_needs_and_map_default() {
        let s = explain_rule("unpinned-uses").unwrap();
        assert!(s.contains("Fix:            yes."), "{s}");
        assert!(
            s.contains("Fix needs:      --online, to resolve the tag of an action to its commit. Without it"),
            "{s}"
        );
        assert!(s.contains("  policies (string-map, default map[])\n"), "{s}");
    }

    #[test]
    fn explain_unknown_and_renamed() {
        let e = explain_rule("no-such-rule").unwrap_err();
        assert!(e.usage);
        assert!(e.message.starts_with("unknown rule ID \"no-such-rule\" in --explain"), "{}", e.message);
        let rr = &jactionlint_config::registry::renamed_rules()[0];
        let e = explain_rule(rr.old).unwrap_err();
        assert!(e.usage);
        assert_eq!(
            e.message,
            format!(
                "the rule ID {} was merged into {} before 2.0. use --explain {}",
                go_quote(rr.old),
                go_quote(rr.id),
                rr.id
            )
        );
    }

    #[test]
    fn checks_section_stops_at_next_heading() {
        let doc = "# Top\n<a id=\"a\"></a>\n<a id=\"b\"></a>\n## A\n\ntext\n<!-- lint -->\n```\n## not a heading\n<!-- kept -->\n```\n## B\nmore\n";
        assert_eq!(checks_section(doc, "a"), "## A\n\ntext\n```\n## not a heading\n<!-- kept -->\n```");
        assert_eq!(checks_section(doc, "missing"), "");
    }
}
