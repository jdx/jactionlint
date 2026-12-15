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
                "include-tags" => into.include_tags = c.follow(v, decode_tag_patterns),
                "exclude-tags" => into.exclude_tags = c.follow(v, decode_tag_patterns),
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

/// How deep braces may nest in a tag pattern. v2 has no limit; a group nested in this many others is an error here,
/// so that a hostile pattern cannot exhaust the stack.
const MAX_TAG_PATTERN_NESTING: usize = 100;

/// `expandBraces`: the patterns which the braces of `p` expand to, `v{1,2}.{0,1}` giving four.
fn expand_braces(p: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    expand_braces_nested(p, 0)
}

/// A group of braces of a pattern and the text before it.
struct BraceGroup<'a> {
    prefix: &'a [u8],
    parts: Vec<&'a [u8]>,
}

/// `expandBraces` of a pattern inside `depth` groups. v2 expands the first group of the pattern and recurses on the
/// text after it; this walks the chain of groups (`prefix {parts} prefix {parts} ... tail`) in a loop, so that a
/// pattern of many groups (`{a}{a}{a}...`) neither uses a frame of the stack per group nor copies the expanded rest
/// again for each. It reports v2's errors in v2's order: those of finding the groups from left to right, then for each
/// group from the last to the first those of its parts and the limit of alternatives.
fn expand_braces_nested(p: &[u8], depth: usize) -> Result<Vec<Vec<u8>>, String> {
    let mut groups = Vec::new();
    let mut rest = p;
    let tail = loop {
        let Some(open) = first_open_brace(rest)? else { break rest };
        let (parts, close) = brace_group(rest, open)?;
        groups.push(BraceGroup { prefix: &rest[..open], parts });
        rest = &rest[close + 1..];
    };
    if groups.is_empty() {
        return Ok(vec![p.to_vec()]);
    }
    if depth >= MAX_TAG_PATTERN_NESTING {
        return Err(format!("the braces nest more than {MAX_TAG_PATTERN_NESTING} deep"));
    }

    // The alternatives of each group, and the number of patterns of the chain after it
    let mut alts = Vec::with_capacity(groups.len());
    let mut after = 1;
    for g in groups.iter().rev() {
        let mut a = Vec::new();
        for part in &g.parts {
            a.extend(expand_braces_nested(part, depth + 1)?);
        }
        if a.len() * after > MAX_TAG_PATTERN_ALTERNATIVES {
            return Err(format!("the braces expand to more than {MAX_TAG_PATTERN_ALTERNATIVES} patterns"));
        }
        after *= a.len();
        alts.push(a);
    }
    alts.reverse();

    // In v2's order: the alternatives of the first group vary slowest
    let mut out: Vec<Vec<u8>> = vec![Vec::new()];
    for (g, a) in groups.iter().zip(&alts) {
        if let [only] = a.as_slice() {
            for x in &mut out {
                x.extend_from_slice(g.prefix);
                x.extend_from_slice(only);
            }
        } else {
            out = out.iter().flat_map(|x| a.iter().map(move |s| [x.as_slice(), g.prefix, s].concat())).collect();
        }
    }
    for x in &mut out {
        x.extend_from_slice(tail);
    }
    Ok(out)
}

/// The offset of the first `{` of the pattern which a backslash does not escape, if there is one. A `}` before it is
/// unmatched.
fn first_open_brace(p: &[u8]) -> Result<Option<usize>, String> {
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            b'\\' => i += 1,
            b'{' => return Ok(Some(i)),
            b'}' => return Err("unmatched } in the pattern".to_string()),
            _ => {}
        }
        i += 1;
    }
    Ok(None)
}

/// The parts of the group of braces which opens at `open`, split at its commas, and the offset of its `}`.
fn brace_group(p: &[u8], open: usize) -> Result<(Vec<&[u8]>, usize), String> {
    let mut depth = 0;
    let mut last = open + 1;
    let mut parts = Vec::new();
    let mut i = open;
    while i < p.len() {
        match p[i] {
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    parts.push(&p[last..i]);
                    return Ok((parts, i));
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

    #[test]
    fn brace_chains_and_nesting() {
        // In v2's order, and with v2's errors in v2's order (a generated set of 32,441 patterns of `{},\ab` gave the
        // same results as expandBraces)
        let alts = |p: &str| expand_braces(p.as_bytes()).map(|v| v.into_iter().map(|a| String::from_utf8(a).unwrap()));
        let got: Vec<String> = alts("x{a,b}y{c,{d,e}}z").unwrap().collect();
        assert_eq!(got, ["xaycz", "xaydz", "xayez", "xbycz", "xbydz", "xbyez"]);
        assert_eq!(alts("\\{a\\}{b,c\\,d}").unwrap().collect::<Vec<_>>(), ["\\{a\\}b", "\\{a\\}c\\,d"]);
        assert_eq!(alts(&"{a,b}".repeat(8)).unwrap().count(), 256);
        let too_many = "the braces expand to more than 256 patterns";
        assert_eq!(alts(&"{a,b}".repeat(9)).unwrap_err(), too_many);
        // The errors of finding the groups come before the limit, as v2 expands the rest first
        assert_eq!(alts(&("{a,b}".repeat(9) + "}")).unwrap_err(), "unmatched } in the pattern");
        assert_eq!(alts(&("{a,b}".repeat(9) + "{")).unwrap_err(), "unmatched { in the pattern");

        // A long chain of groups uses neither a frame of the stack nor a copy of the rest per group
        let n = 200_000;
        let got: Vec<String> = alts(&"{a}".repeat(n)).unwrap().collect();
        assert_eq!(got, ["a".repeat(n)]);
        let p = TagPattern::compile(&("v{1,2}".to_string() + &"{.}".repeat(1000) + "*")).unwrap();
        assert!(p.matches(&format!("v2{}x", ".".repeat(1000))));

        // Nesting is bounded
        let nested = |d: usize| "{".repeat(d) + "a" + &"}".repeat(d);
        assert_eq!(alts(&nested(MAX_TAG_PATTERN_NESTING)).unwrap().collect::<Vec<_>>(), ["a"]);
        assert_eq!(alts(&nested(MAX_TAG_PATTERN_NESTING + 1)).unwrap_err(), "the braces nest more than 100 deep");
        assert_eq!(alts(&nested(200_000)).unwrap_err(), "the braces nest more than 100 deep");
    }

    /// `TestTagPatterns`.
    #[test]
    fn tag_patterns_of_v2() {
        for (pat, tag, want) in [
            ("v*", "v1.2.3", true),
            ("v*", "1.2.3", false),
            ("*-{alpha,beta,rc}*", "v1.0.0-rc.1", true),
            ("*-{alpha,beta,rc}*", "v1.0.0-beta", true),
            ("*-{alpha,beta,rc}*", "v1.0.0", false),
            ("v{1,2}.*", "v2.4.0", true),
            ("v{1,2}.*", "v3.4.0", false),
            ("v{1,{2,3}}", "v3", true),
            ("v1.?.0", "v1.4.0", true),
            ("v1.[0-4].0", "v1.5.0", false),
            ("v1.[!0-4].0", "v1.5.0", true),
            (r"v1\*", "v1*", true),
            ("v1.0", "v1x0", false),
            (r"v\{1,2\}", "v2", false),
            (r"v\{1,2\}", "v{1,2}", true),
        ] {
            let p = TagPattern::compile(pat).unwrap_or_else(|e| panic!("{pat:?}: {e}"));
            assert_eq!(p.matches(tag), want, "{pat:?} matches {tag:?}");
        }
        for bad in ["", "v{1,2", "v1}", "v[1", r"v2\", &"{1,2}".repeat(20)] {
            assert!(TagPattern::compile(bad).is_err(), "{bad:?} must be an error");
        }
    }

    /// `TestUpdateConfig`.
    #[test]
    fn update_config() {
        let cfg = crate::parse_config(
            b"update:\n  cooldown-days: 7\n  freeze: true\n  include-tags: \"v*\"\n  exclude-tags: [\"*-{alpha,beta,rc}*\"]\n  exclude-prereleases: true\n  require-immutable-releases: true\n",
        )
        .unwrap();
        let u = &cfg.update;
        assert_eq!(
            (u.cooldown_days, u.freeze, u.exclude_prereleases, u.require_immutable_releases),
            (Some(7), Some(true), Some(true), Some(true))
        );
        assert_eq!(u.include_tags, Some(vec!["v*".to_string()]));
        assert_eq!(u.exclude_tags.as_ref().map(Vec::len), Some(1));
        for bad in [
            "update:\n  include-tags: true\n",
            "update:\n  exclude-tags: [false]\n",
            "update:\n  include-tags: 1.2\n",
            "update:\n  cooldown-days: 100000\n",
            "update:\n  cooldown: 7\n",
            "update:\n  cooldown-days: -1\n",
            "update:\n  include-tags: \"v{1\"\n",
        ] {
            assert!(crate::parse_config(bad.as_bytes()).is_err(), "{bad:?} must be an error");
        }
    }
}
