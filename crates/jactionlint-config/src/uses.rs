//! The parts of uses.go and uses_pattern.go which the `uses` of `ignores` matches with: the parsed form of a `uses:`
//! value and the patterns of actions (`actions/checkout`, `actions/*`, `owner/repo@v1`).

/// `selfRepositoryUsesPrefix`: `$/path` names a path in the repository which runs the workflow, like `./path`.
pub const SELF_REPOSITORY_USES_PREFIX: &str = "$/";

/// `canonLocalUsesSpec`: the `./` form of a local `uses:` value (`./x` or `$/x`), or `None`.
pub fn canon_local_uses_spec(spec: &str) -> Option<String> {
    if spec.starts_with("./") {
        return Some(spec.to_string());
    }
    spec.strip_prefix(SELF_REPOSITORY_USES_PREFIX).map(|p| format!("./{p}"))
}

/// What a `uses:` value refers to (`UsesKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsesKind {
    Invalid,
    Action,
    ReusableWorkflow,
    Docker,
    Local,
}

/// The parts of a `uses:` value (`UsesRef`). Only the fields the matching needs are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsesRef {
    pub raw: String,
    pub kind: UsesKind,
    pub owner: String,
    pub repo: String,
    pub subpath: String,
    pub reference: String,
    pub has_ref: bool,
    /// The `./` form of a local path.
    pub path: String,
    pub image: String,
}

impl UsesRef {
    /// `ParseUses`.
    pub fn parse(spec: &str) -> UsesRef {
        let mut u = UsesRef {
            raw: spec.to_string(),
            kind: UsesKind::Invalid,
            owner: String::new(),
            repo: String::new(),
            subpath: String::new(),
            reference: String::new(),
            has_ref: false,
            path: String::new(),
            image: String::new(),
        };
        if let Some(p) = canon_local_uses_spec(spec) {
            u.kind = UsesKind::Local;
            u.path = p;
            return u;
        }
        if let Some(rest) = spec.strip_prefix("docker://") {
            let mut name = rest;
            if let Some(i) = name.find('@') {
                name = &name[..i];
            }
            let colon = name.rfind(':').map(|i| i as isize).unwrap_or(-1);
            let slash = name.rfind('/').map(|i| i as isize).unwrap_or(-1);
            if colon > slash {
                name = &name[..colon as usize];
            }
            u.image = name.to_string();
            u.kind = if name.is_empty() { UsesKind::Invalid } else { UsesKind::Docker };
            return u;
        }
        let mut s = spec;
        if let Some(i) = s.find('@') {
            u.reference = s[i + 1..].to_string();
            u.has_ref = true;
            s = &s[..i];
        }
        let slash = s.find('/');
        if let Some(i) = slash {
            u.owner = s[..i].to_string();
            let rest = &s[i + 1..];
            match rest.find('/') {
                Some(j) => {
                    u.repo = rest[..j].to_string();
                    u.subpath = rest[j + 1..].to_string();
                }
                None => u.repo = rest.to_string(),
            }
        }
        u.kind = if !u.has_ref || slash.is_none() || u.owner.is_empty() || u.repo.is_empty() || u.reference.is_empty() {
            UsesKind::Invalid
        } else if is_workflow_file_path(&u.subpath) {
            UsesKind::ReusableWorkflow
        } else {
            UsesKind::Action
        };
        u
    }

    /// Whether the value refers to a repository on GitHub.
    pub fn is_repo(&self) -> bool {
        matches!(self.kind, UsesKind::Action | UsesKind::ReusableWorkflow)
    }

    /// `CanonicalName`.
    pub fn canonical_name(&self) -> String {
        match self.kind {
            UsesKind::Action | UsesKind::ReusableWorkflow => {
                let mut n = format!("{}/{}", self.owner.to_lowercase(), self.repo.to_lowercase());
                let p = self.subpath.trim_end_matches('/');
                if !p.is_empty() {
                    n.push('/');
                    n.push_str(p);
                }
                n
            }
            UsesKind::Docker => self.image.clone(),
            UsesKind::Local => self.path.clone(),
            UsesKind::Invalid => String::new(),
        }
    }
}

fn is_workflow_file_path(p: &str) -> bool {
    let p = p.to_lowercase();
    p.ends_with(".yml") || p.ends_with(".yaml")
}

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
