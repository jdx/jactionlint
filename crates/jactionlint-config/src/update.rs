//! The "update" mapping of the configuration (config_update.go) and the tag patterns of its "include-tags" and
//! "exclude-tags" (update_glob.go).

use jactionlint_core::gofmt::go_quote;
use jactionlint_yaml::{Kind, Node};

use crate::construct::Ctor;
use crate::goregex::{GoRegexp, quote_meta};

/// `maxCooldownDays`.
pub const MAX_COOLDOWN_DAYS: i64 = 36500;

pub(crate) const UPDATE_CONFIG_KEYS: &[&str] =
    &["cooldown-days", "freeze", "include-tags", "exclude-tags", "exclude-prereleases", "require-immutable-releases"];

/// The "update" mapping (`UpdateConfig`): the defaults of `jactionlint update`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateConfig {
    pub cooldown_days: Option<i64>,
    pub freeze: Option<bool>,
    pub include_tags: Option<Vec<String>>,
    pub exclude_tags: Option<Vec<String>>,
    pub exclude_prereleases: Option<bool>,
    pub require_immutable_releases: Option<bool>,
}

impl UpdateConfig {
    pub(crate) fn decode(c: &mut Ctor, n: &Node, into: &mut UpdateConfig) {
        let Some(pairs) = c.mapping(n, "jactionlint.UpdateConfig") else { return };
        for (k, v) in pairs {
            let Some(key) = c.key(k) else { continue };
            let null = v.is_null();
            match key.as_str() {
                "cooldown-days" => into.cooldown_days = c.int(v).or((!null).then_some(0)),
                "freeze" => into.freeze = c.bool(v).or((!null).then_some(false)),
                "include-tags" => into.include_tags = decode_tag_patterns(c, v),
                "exclude-tags" => into.exclude_tags = decode_tag_patterns(c, v),
                "exclude-prereleases" => into.exclude_prereleases = c.bool(v).or((!null).then_some(false)),
                "require-immutable-releases" => {
                    into.require_immutable_releases = c.bool(v).or((!null).then_some(false))
                }
                _ => {}
            }
        }
    }

    /// `merge`: copies the key of `over`.
    pub fn merge(&mut self, over: &UpdateConfig, key: &str) {
        match key {
            "cooldown-days" => self.cooldown_days = over.cooldown_days,
            "freeze" => self.freeze = over.freeze,
            "include-tags" => self.include_tags = over.include_tags.clone(),
            "exclude-tags" => self.exclude_tags = over.exclude_tags.clone(),
            "exclude-prereleases" => self.exclude_prereleases = over.exclude_prereleases,
            "require-immutable-releases" => self.require_immutable_releases = over.require_immutable_releases,
            _ => {}
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(d) = self.cooldown_days
            && !(0..=MAX_COOLDOWN_DAYS).contains(&d)
        {
            return Err(format!("\"update.cooldown-days\" must be between 0 and {MAX_COOLDOWN_DAYS}, got {d}"));
        }
        for (key, pats) in [("include-tags", &self.include_tags), ("exclude-tags", &self.exclude_tags)] {
            for p in pats.iter().flatten() {
                TagPattern::compile(p)
                    .map_err(|e| format!("invalid pattern {} in \"update.{key}\": {e}", go_quote(p)))?;
            }
        }
        Ok(())
    }
}

/// `isYAMLString`: the scalar is a string, not a boolean, number or null that YAML resolves from its spelling.
fn is_yaml_string(n: &Node) -> bool {
    n.tag.is_empty() || n.tag == "!!str"
}

/// `TagPatterns.UnmarshalYAML`: one string or a list of strings.
fn decode_tag_patterns(c: &mut Ctor, n: &Node) -> Option<Vec<String>> {
    if n.is_null() {
        return None;
    }
    match n.kind {
        Kind::Scalar => {
            if !is_yaml_string(n) {
                c.custom_error(
                    n,
                    format!(
                        "yaml: the tag pattern {} at line {}, column {} is not a string: quote it",
                        go_quote(&n.value),
                        n.line,
                        n.column
                    ),
                );
                return Some(Vec::new());
            }
            Some(vec![n.value.clone()])
        }
        Kind::Sequence => {
            let mut out = Vec::new();
            for it in &n.content {
                if it.kind != Kind::Scalar || !is_yaml_string(it) {
                    c.custom_error(
                        n,
                        format!("yaml: the tag patterns must be strings at line {}, column {}", it.line, it.column),
                    );
                    return Some(Vec::new());
                }
                out.push(it.value.clone());
            }
            Some(out)
        }
        _ => {
            c.custom_error(
                n,
                format!(
                    "yaml: the tag patterns must be a string or a list of strings at line {}, column {}",
                    n.line, n.column
                ),
            );
            Some(Vec::new())
        }
    }
}

/// A glob pattern of tags (`tagPattern`): `*` and `?` match any characters, `[...]` a class (`[!...]` negated), `{a,b}`
/// alternatives and `\` escapes.
#[derive(Debug, Clone)]
pub struct TagPattern {
    res: Vec<GoRegexp>,
}

const MAX_TAG_PATTERN_ALTERNATIVES: usize = 256;

impl TagPattern {
    /// `compileTagPattern`.
    pub fn compile(p: &str) -> Result<TagPattern, String> {
        if p.is_empty() {
            return Err("the pattern is empty".to_string());
        }
        let mut res = Vec::new();
        for a in expand_braces(p.as_bytes())? {
            res.push(glob_to_regexp(&a)?);
        }
        Ok(TagPattern { res })
    }

    pub fn matches(&self, name: &str) -> bool {
        self.res.iter().any(|r| r.is_match(name))
    }
}

/// `expandBraces`.
fn expand_braces(p: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut open = None;
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            b'\\' => i += 1,
            b'{' => open = Some(i),
            b'}' => return Err("unmatched } in the pattern".to_string()),
            _ => {}
        }
        if open.is_some() {
            break;
        }
        i += 1;
    }
    let Some(open) = open else { return Ok(vec![p.to_vec()]) };
    let mut depth = 0;
    let mut last = open + 1;
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut i = open;
    while i < p.len() {
        match p[i] {
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    parts.push(&p[last..i]);
                    let rest = expand_braces(&p[i + 1..])?;
                    let mut subs = Vec::new();
                    let mut total = 0;
                    for part in &parts {
                        let sub = expand_braces(part)?;
                        total += sub.len();
                        subs.push(sub);
                    }
                    if total * rest.len() > MAX_TAG_PATTERN_ALTERNATIVES {
                        return Err(format!("the braces expand to more than {MAX_TAG_PATTERN_ALTERNATIVES} patterns"));
                    }
                    let mut out = Vec::new();
                    for sub in subs {
                        for s in sub {
                            for r in &rest {
                                let mut v = p[..open].to_vec();
                                v.extend_from_slice(&s);
                                v.extend_from_slice(r);
                                out.push(v);
                            }
                        }
                    }
                    return Ok(out);
                }
            }
            b',' if depth == 1 => {
                parts.push(&p[last..i]);
                last = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    Err("unmatched { in the pattern".to_string())
}

/// `globToRegexp`. Like v2, it works on bytes: a byte of a character which is not ASCII is quoted as the character of
/// its value (Latin-1).
fn glob_to_regexp(g: &[u8]) -> Result<GoRegexp, String> {
    let mut b = String::from("^");
    let mut i = 0;
    while i < g.len() {
        let c = g[i];
        match c {
            b'*' => b.push_str(".*"),
            b'?' => b.push('.'),
            b'[' => {
                let Some(end) = g[i + 1..].iter().position(|&x| x == b']') else {
                    return Err("missing ] in the pattern".to_string());
                };
                let mut set = String::from_utf8_lossy(&g[i + 1..i + 1 + end]).into_owned();
                if let Some(rest) = set.strip_prefix('!') {
                    set = format!("^{rest}");
                }
                b.push('[');
                b.push_str(&set);
                b.push(']');
                i += end + 1;
            }
            b'\\' => {
                if i + 1 >= g.len() {
                    return Err("the pattern ends with a backslash".to_string());
                }
                i += 1;
                b.push_str(&quote_meta(&char::from(g[i]).to_string()));
            }
            _ => b.push_str(&quote_meta(&char::from(c).to_string())),
        }
        i += 1;
    }
    b.push('$');
    GoRegexp::compile(&b).map_err(|e| format!("invalid pattern: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_patterns() {
        let p = TagPattern::compile("v{1,2}.*").unwrap();
        assert!(p.matches("v1.0") && p.matches("v2.3") && !p.matches("v3.0"));
        assert!(TagPattern::compile("*-{alpha,beta,rc}*").unwrap().matches("v1-rc1"));
        assert_eq!(TagPattern::compile("a}").unwrap_err(), "unmatched } in the pattern");
        assert_eq!(TagPattern::compile("{a").unwrap_err(), "unmatched { in the pattern");
        assert_eq!(TagPattern::compile("[a").unwrap_err(), "missing ] in the pattern");
        assert_eq!(TagPattern::compile("a\\").unwrap_err(), "the pattern ends with a backslash");
        assert_eq!(
            TagPattern::compile("[z-a]").unwrap_err(),
            "invalid pattern: error parsing regexp: invalid character class range: `z-a`"
        );
        assert!(TagPattern::compile("[!a]").unwrap().matches("b"));
    }
}
