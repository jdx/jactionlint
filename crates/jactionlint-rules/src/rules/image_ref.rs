//! The port of image_ref.go: what the rules about container images share. How an image reference is normalized, and
//! the glob patterns of the policies of unpinned-images and of the allow and deny lists of forbidden-uses. The
//! patterns are validated with the configuration (jactionlint-config); an invalid one never matches here.

use std::collections::BTreeMap;

use jactionlint_core::gofmt::go_to_lower;
use regex::Regex;

/// `imageRefParts`: the name of an image reference (with the registry, if written), its tag and its digest. The
/// name keeps a registry host with a port (`localhost:5000/img`).
pub fn image_ref_parts(r: &str) -> (&str, &str, &str) {
    let (mut name, mut tag, mut digest) = (r, "", "");
    if let Some(i) = name.find('@') {
        digest = &name[i + 1..];
        name = &name[..i];
    }
    if let Some(i) = name.rfind(':')
        && !name[i + 1..].contains('/')
    {
        tag = &name[i + 1..];
        name = &name[..i];
    }
    (name, tag, digest)
}

/// `normalizedImageName`: the name of the image with the registry written out: "node" is "docker.io/library/node"
/// and "grafana/grafana" is "docker.io/grafana/grafana". The case is lowered, since registries do not know upper
/// case names.
pub fn normalized_image_name(name: &str) -> String {
    let name = go_to_lower(name);
    match name.split_once('/') {
        Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => {
            let first = if first == "index.docker.io" || first == "registry-1.docker.io" { "docker.io" } else { first };
            if first == "docker.io" && !rest.contains('/') {
                return format!("docker.io/library/{rest}");
            }
            format!("{first}/{rest}")
        }
        Some(_) => format!("docker.io/{name}"),
        None => format!("docker.io/library/{name}"),
    }
}

/// `imagePattern`: a glob pattern for the images of a policy or a list: "*" matches any characters, "/" included. A
/// pattern without a tag matches the name of the image, written as in the workflow or with the registry written out
/// ("node" and "docker.io/library/node" are the same). A pattern with a tag ("node:20", "ghcr.io/o/*:v1") matches
/// the name and the tag, and a tag of "*" matches any (also none).
#[derive(Debug, Clone)]
pub struct ImagePattern {
    raw: String,
    /// The expressions of the name as written and, when it differs, of the name with the registry written out.
    res: Vec<Regex>,
    has_tag: bool,
    /// The number of literal characters before the first "*" of the normalized form of the name, and the number of
    /// "*" of that form.
    prefix: usize,
    wildcards: usize,
}

impl ImagePattern {
    /// `parseImagePattern`. `None` for an invalid pattern, whose message the validation of the configuration
    /// reports.
    pub fn parse(s: &str) -> Option<ImagePattern> {
        if s.is_empty() || s.contains([' ', '\t', '@']) || s.contains("://") {
            return None;
        }
        let lower = go_to_lower(s);
        let (name, tag, _) = image_ref_parts(&lower);
        let has_tag = !tag.is_empty();
        let mut forms = vec![name.to_string()];
        if !name.is_empty() && name != "*" {
            let n = normalized_image_name(name);
            if n != name {
                forms.push(n);
            }
        }
        let mut res = Vec::new();
        for f in &forms {
            res.push(glob_regexp(f, tag, has_tag)?);
        }
        let (mut prefix, mut wildcards) = (0, 0);
        for (k, f) in forms.iter().enumerate() {
            let p = f.find('*').unwrap_or(f.len());
            if k == 0 || p > prefix {
                prefix = p;
                wildcards = f.matches('*').count();
            }
        }
        Some(ImagePattern { raw: s.to_string(), res, has_tag, prefix, wildcards })
    }

    /// `matches`: the image reference (a name with an optional tag and digest) matches: some form of the pattern
    /// matches some form of the image.
    pub fn matches(&self, r: &str) -> bool {
        let (name, tag, _) = image_ref_parts(r);
        for n in [go_to_lower(name), normalized_image_name(name)] {
            let cand = if self.has_tag { format!("{n}:{tag}") } else { n };
            let cand = go_to_lower(&cand);
            if self.res.iter().any(|re| re.is_match(&cand)) {
                return true;
            }
        }
        false
    }

    /// `moreSpecific`: the pattern is more specific than the other one: more literal characters before the first
    /// wildcard in the normalized pattern, then fewer wildcards, then a tag, then the longer pattern as written.
    fn more_specific(&self, b: &ImagePattern) -> bool {
        if self.prefix != b.prefix {
            return self.prefix > b.prefix;
        }
        if self.wildcards != b.wildcards {
            return self.wildcards < b.wildcards;
        }
        if self.has_tag != b.has_tag {
            return self.has_tag;
        }
        self.raw.len() > b.raw.len()
    }
}

/// `globRegexp`: a name with "*" (which matches any characters) as an anchored expression, with the tag when it has
/// one.
fn glob_regexp(name: &str, tag: &str, has_tag: bool) -> Option<Regex> {
    let glob = |s: &str| s.split('*').map(regex::escape).collect::<Vec<_>>().join(".*");
    let mut b = format!("^{}", glob(name));
    if has_tag {
        b.push(':');
        b.push_str(&glob(tag));
    }
    b.push('$');
    Regex::new(&b).ok()
}

/// `imagePatternMatches`: the first of the patterns which the image matches. Invalid patterns do not match.
pub fn image_pattern_matches<'p>(patterns: &'p [String], r: &str) -> Option<&'p str> {
    patterns.iter().find(|s| ImagePattern::parse(s).is_some_and(|p| p.matches(r))).map(String::as_str)
}

/// `imagePolicy`: how strongly an image must be pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImagePolicy {
    /// A content digest.
    HashPin,
    /// A tag other than "latest", or a digest.
    TagPin,
    /// Nothing.
    Any,
}

/// `parseImagePolicy`.
pub fn parse_image_policy(s: &str) -> Option<ImagePolicy> {
    match s {
        "hash-pin" => Some(ImagePolicy::HashPin),
        "tag-pin" | "ref-pin" => Some(ImagePolicy::TagPin),
        "any" => Some(ImagePolicy::Any),
        _ => None,
    }
}

/// `imagePolicyFor`: the policy of the most specific pattern that matches the image, or the fallback when no pattern
/// does. Patterns are tried in lexical order, so of two which are equally specific the first one wins.
pub fn image_policy_for(policies: &BTreeMap<String, String>, r: &str, fallback: ImagePolicy) -> ImagePolicy {
    let mut best = fallback;
    let mut best_pat: Option<ImagePattern> = None;
    for (raw, pol) in policies {
        let Some(p) = ImagePattern::parse(raw) else { continue };
        if !p.matches(r) {
            continue;
        }
        let Some(pol) = parse_image_policy(pol) else { continue };
        if best_pat.as_ref().is_some_and(|b| !p.more_specific(b)) {
            continue;
        }
        best = pol;
        best_pat = Some(p);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_and_names() {
        assert_eq!(image_ref_parts("node"), ("node", "", ""));
        assert_eq!(image_ref_parts("localhost:5000/img:1@sha256:ab"), ("localhost:5000/img", "1", "sha256:ab"));
        assert_eq!(image_ref_parts("localhost:5000/img"), ("localhost:5000/img", "", ""));
        assert_eq!(normalized_image_name("Node"), "docker.io/library/node");
        assert_eq!(normalized_image_name("grafana/grafana"), "docker.io/grafana/grafana");
        assert_eq!(normalized_image_name("index.docker.io/node"), "docker.io/library/node");
        assert_eq!(normalized_image_name("ghcr.io/o/a"), "ghcr.io/o/a");
        assert_eq!(normalized_image_name("localhost/a"), "localhost/a");
    }

    #[test]
    fn patterns() {
        let m = |p: &str, r: &str| ImagePattern::parse(p).unwrap().matches(r);
        assert!(m("node", "node:20"));
        assert!(m("docker.io/library/node", "node"));
        assert!(m("node:20", "node:20"));
        assert!(!m("node:20", "node:22"));
        assert!(m("ghcr.io/*", "ghcr.io/o/a:1"));
        assert!(m("node:*", "node"));
        assert!(m("GHCR.io/My-Org/*", "ghcr.io/my-org/tool"));
        assert!(!m("ghcr.io/o/*", "ghcr.io/other/a"));
        for bad in ["", "a b", "a@b", "docker://a"] {
            assert!(ImagePattern::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn policies() {
        let p: BTreeMap<String, String> =
            [("*", "any"), ("ghcr.io/*", "tag-pin"), ("node:20", "hash-pin"), ("node", "any")]
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
        assert_eq!(image_policy_for(&p, "alpine", ImagePolicy::HashPin), ImagePolicy::Any);
        assert_eq!(image_policy_for(&p, "ghcr.io/o/a", ImagePolicy::HashPin), ImagePolicy::TagPin);
        assert_eq!(image_policy_for(&p, "node:20", ImagePolicy::TagPin), ImagePolicy::HashPin);
        assert_eq!(image_policy_for(&p, "node:22", ImagePolicy::TagPin), ImagePolicy::Any);
        assert_eq!(image_policy_for(&BTreeMap::new(), "x", ImagePolicy::TagPin), ImagePolicy::TagPin);
    }
}
