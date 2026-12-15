//! The patterns of actions of uses_pattern.go (`actions/checkout`, `actions/*`, `owner/repo@v1`), which the `uses` of
//! `ignores` matches with, and the parsed form of a `uses:` value of uses.go, which is in jactionlint-workflow.

pub use jactionlint_workflow::uses::{SELF_REPOSITORY_USES_PREFIX, UsesKind, UsesRef, canon_local_uses_spec};

/// A pattern of actions (`UsesPattern`): `owner/repo`, `owner/repo/path`, `owner/*`, `*`, with an optional `@ref`.
/// Names are compared without regard to case; refs with `*` as a wildcard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsesPattern {
    raw: String,
    name: String,
    reference: String,
    has_ref: bool,
}

impl UsesPattern {
    /// `ParseUsesPattern`.
    pub fn parse(s: &str) -> UsesPattern {
        let mut name = s.trim();
        let mut reference = String::new();
        let mut has_ref = false;
        if let Some(i) = name.find('@') {
            reference = name[i + 1..].to_string();
            has_ref = true;
            name = &name[..i];
        }
        UsesPattern { raw: s.to_string(), name: name.trim_end_matches('/').to_lowercase(), reference, has_ref }
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// `Match`.
    pub fn matches(&self, u: &UsesRef) -> bool {
        if !u.is_repo() {
            return false;
        }
        if self.has_ref && !wildcard_match(&self.reference, &u.reference) {
            return false;
        }
        let name = u.canonical_name().to_lowercase();
        let p = &self.name;
        if p == "*" {
            true
        } else if p.ends_with("/*") && p.matches('*').count() == 1 {
            let prefix = &p[..p.len() - 2];
            name == prefix || name.starts_with(&format!("{prefix}/"))
        } else if p.contains('*') {
            wildcard_match(p, &name)
        } else {
            name == *p
        }
    }
}

/// `wildcardMatch`: `*` matches any characters, `/` too.
pub fn wildcard_match(pattern: &str, s: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == s;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let Some(mut s) = s.strip_prefix(parts[0]) else { return false };
    let last = parts[parts.len() - 1];
    for mid in &parts[1..parts.len() - 1] {
        let Some(i) = s.find(mid) else { return false };
        s = &s[i + mid.len()..];
    }
    s.ends_with(last) && s.len() >= last.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_match() {
        let u = UsesRef::parse("Actions/Checkout@v4");
        assert_eq!(u.kind, UsesKind::Action);
        assert_eq!(u.canonical_name(), "actions/checkout");
        assert!(UsesPattern::parse("actions/checkout").matches(&u));
        assert!(UsesPattern::parse("actions/*").matches(&u));
        assert!(UsesPattern::parse("actions/checkout@v*").matches(&u));
        assert!(!UsesPattern::parse("actions/checkout@v3").matches(&u));
        assert!(UsesPattern::parse("*").matches(&u));
        assert!(UsesPattern::parse("act*/check*").matches(&u));
        let w = UsesRef::parse("o/r/.github/workflows/x.yml@main");
        assert_eq!(w.kind, UsesKind::ReusableWorkflow);
        assert_eq!(UsesRef::parse("docker://alpine:3.20").image, "alpine");
        assert_eq!(UsesRef::parse("$/x").path, "./x");
        assert_eq!(UsesRef::parse("o/r").kind, UsesKind::Invalid);
        assert!(wildcard_match("a*b*c", "aXbYc"));
        assert!(!wildcard_match("a*bc", "abc"[..2].as_ref()));
    }
}
