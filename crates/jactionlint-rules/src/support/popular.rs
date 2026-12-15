//! The key of the data set of the popular actions which a `uses:` value stands for (popular_resolve.go), and the
//! version which the comment of a pinned `uses:` names (online_comment_version.go and `commentVersion` of
//! rule_online.go). The actions rules and the expression rule share them, and the online rules will.

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_data::popular_actions::{is_outdated_popular_action, popular_action};
use jactionlint_workflow::ast::{Str, go_space};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};
use regex::Regex;

/// What the major version of a [`PopularSpec`] was taken from (`popularRefSource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PopularRefSource {
    /// A `uses:` value which is a key of the data set as it is.
    #[default]
    Exact,
    /// A version tag which is more specific than the major version: v4.2.4, v4.2, 4.2.4.
    FromTag,
    /// A commit SHA whose version comment names the version: `# v4.2.4`. The comment is the only evidence: nothing
    /// here checks that it is true.
    FromComment,
}

/// The key of the data set which a `uses:` value stands for (`popularSpec`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PopularSpec {
    /// "owner/repo@vN", "owner/repo/path@vN" or the `uses:` value itself.
    pub key: String,
    pub source: PopularRefSource,
    /// The version the comment names, as written, when the source is [`PopularRefSource::FromComment`].
    pub comment: String,
}

impl PopularSpec {
    /// `note`: says in a message which data was used for a `uses:` value which is not a key of the data set as it
    /// is, and what that rests on. Empty for a value which is a key.
    pub fn note(&self) -> String {
        match self.source {
            PopularRefSource::FromTag => {
                format!(" (checked as {}, the major version of the tag)", go_quote(&self.key))
            }
            PopularRefSource::FromComment => format!(
                " (checked as {}: the version comment \"# {}\" says so, and nothing verifies the comment)",
                go_quote(&self.key),
                self.comment
            ),
            PopularRefSource::Exact => String::new(),
        }
    }

    /// `describe`: names the action in a message: the `uses:` value as written, then the note.
    pub fn describe(&self, raw: &str) -> String {
        go_quote(raw) + &self.note()
    }
}

/// `popularMajorRe`: a version tag of any precision and nothing else. Leading zeros are not a version number.
static POPULAR_MAJOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([vV]?)(0|[1-9][0-9]*)((?:\.[0-9]+){0,2})$").unwrap());

/// `versionTokenRe`: one word of a comment which looks like a version.
static VERSION_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[vV]?[0-9]+(?:\.[0-9]+)+(?:-[0-9A-Za-z.-]+)?$|^[vV][0-9]+$").unwrap());

/// `reVersionToken` (rule_online.go): a version as a comment names it. Go's `\d` is ASCII.
pub static RE_VERSION_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[vV]?[0-9]+(?:\.[0-9]+)*(?:-[0-9A-Za-z.-]+)?$").unwrap());

/// `majorOfVersion`: the major version tag ("v4") of a version such as "v4", "v4.2", "v4.2.4" or "4.2.4". A bare
/// number without a dot ("4") is not taken for a version.
pub fn major_of_version(v: &str) -> Option<String> {
    let m = POPULAR_MAJOR_RE.captures(v)?;
    if m[1].is_empty() && m[3].is_empty() {
        return None;
    }
    Some(format!("v{}", &m[2]))
}

/// The prefixes of a version in a comment: `tag=v4`.
const VERSION_PREFIXES: [&str; 6] = ["tag=", "tag:", "version=", "version:", "ver:", "ver="];

/// The characters around a version which are not part of it.
const VERSION_CUTSET: &[char] = &['`', '\'', '"', '(', ')', ',', ';'];

/// `ratchetPrefix`: starts the version comment of a pin written by ratchet: `# ratchet:actions/checkout@v4`.
pub const RATCHET_PREFIX: &str = "ratchet:";

/// `ratchetSlug`: how ratchet names the action in its comment: "owner/repo" and the path inside it.
pub fn ratchet_slug(r: &UsesRef) -> String {
    let mut slug = format!("{}/{}", r.owner, r.repo);
    let sub = r.subpath.trim_matches('/');
    if !sub.is_empty() {
        slug.push('/');
        slug.push_str(sub);
    }
    slug
}

/// `hasPrefixFold`: `s` starts with `p` in any case.
fn has_prefix_fold(s: &str, p: &str) -> bool {
    s.len() >= p.len() && s.is_char_boundary(p.len()) && go_equal_fold(&s[..p.len()], p)
}

/// `commentVersionAt`: the version which the text of a comment after a pinned `uses:` starts with, and where it is:
/// `text[start..end]` is the version. With `r` (the action the comment is about) it also reads the form of ratchet,
/// "ratchet:owner/repo@v4", when the repository it names is the one of `r`.
pub fn comment_version_at(text: &str, r: Option<&UsesRef>) -> Option<(String, usize, usize)> {
    let mut base = text.len() - text.trim_start_matches(go_space).len();
    let mut rest = &text[base..];
    if has_prefix_fold(rest, RATCHET_PREFIX) {
        let r = r?;
        let mut word = &rest[RATCHET_PREFIX.len()..];
        if let Some(i) = word.find([' ', '\t']) {
            word = &word[..i];
        }
        let at = word.rfind('@')?;
        if !go_equal_fold(&word[..at], &ratchet_slug(r)) {
            return None;
        }
        let v = &word[at + 1..];
        if !RE_VERSION_TOKEN.is_match(v) {
            return None;
        }
        let start = base + RATCHET_PREFIX.len() + at + 1;
        return Some((v.to_string(), start, start + v.len()));
    }
    for p in VERSION_PREFIXES {
        if has_prefix_fold(rest, p) {
            let after = &rest[p.len()..];
            let trimmed = after.trim_start_matches(go_space);
            base += p.len() + after.len() - trimmed.len();
            rest = trimmed;
            break;
        }
    }
    let mut word = rest;
    if let Some(i) = word.find([' ', '\t']) {
        word = &word[..i];
    }
    let lead = word.len() - word.trim_start_matches(VERSION_CUTSET).len();
    let w = word.trim_matches(VERSION_CUTSET);
    if !RE_VERSION_TOKEN.is_match(w) {
        return None;
    }
    let start = base + lead;
    Some((w.to_string(), start, start + w.len()))
}

/// `commentVersion` (rule_online.go): the version which the text of a comment starts with.
pub fn comment_version(text: &str) -> Option<String> {
    comment_version_at(text, None).map(|v| v.0)
}

/// `unambiguousCommentVersion`: the version a comment names when it names exactly one: "v4.2.4", "tag=v4.2.4" and
/// "v4.2.4 (note)" do, "v4 -> v5" and "v4 (was v3)" do not.
pub fn unambiguous_comment_version(text: &str) -> Option<String> {
    let v = comment_version(text)?;
    let mut first = true;
    for w in text.trim_matches(go_space).split_whitespace() {
        let mut w = w.trim_matches(VERSION_CUTSET);
        for p in VERSION_PREFIXES {
            if has_prefix_fold(w, p) {
                w = &w[p.len()..];
                break;
            }
        }
        if VERSION_TOKEN_RE.is_match(w) {
            if !first {
                return None;
            }
            first = false;
        }
    }
    Some(v)
}

/// `resolvePopularSpec`: the key of the popular actions data set which the `uses:` value of a step stands for, or
/// `None` when it is none of the known forms. The value as written wins; the major version is derived only when that
/// is not a key. `comments` are the comments of the file of the step.
///
/// Nothing is guessed: a commit without a version comment, a comment that names several versions, a branch, a
/// pre-release and a short SHA stand for nothing.
pub fn resolve_popular_spec(
    r: &UsesRef,
    uses: Option<&Str>,
    comments: Option<&CommentIndex>,
    known: impl Fn(&str) -> bool,
) -> Option<PopularSpec> {
    if known(&r.raw) {
        return Some(PopularSpec { key: r.raw.clone(), ..Default::default() });
    }
    if r.kind != UsesKind::Action || r.dynamic || !r.has_ref {
        return None;
    }
    let (base, _) = r.raw.split_once('@')?;
    match r.ref_kind {
        RefKind::SemverTag => {
            let k = format!("{base}@{}", major_of_version(&r.reference)?);
            known(&k).then_some(PopularSpec { key: k, source: PopularRefSource::FromTag, comment: String::new() })
        }
        RefKind::FullSha => {
            let c = comments?.inline(uses?.pos.line)?;
            let v = unambiguous_comment_version(&c.text)?;
            let k = format!("{base}@{}", major_of_version(&v)?);
            known(&k).then_some(PopularSpec { key: k, source: PopularRefSource::FromComment, comment: v })
        }
        _ => None,
    }
}

/// `knownPopularAction`: the data set has the action: its inputs or an outdated runner.
pub fn known_popular_action(spec: &str) -> bool {
    popular_action(spec).is_some() || is_outdated_popular_action(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_workflow::ast::Pos;

    /// `TestResolvePopularSpec`.
    #[test]
    fn resolve() {
        const SHA: &str = "0400d5f644dc74513175e3cd8d07132dd4860809";
        let known = |s: &str| s == "actions/cache@v4" || s == "actions/checkout/sub@v3";
        use PopularRefSource::*;
        let sha = |c: &str| format!("actions/cache@{SHA}#{c}");
        for (case, want, source) in [
            ("actions/cache@v4#".to_string(), "actions/cache@v4", Exact),
            ("actions/cache@v4.2.4#".into(), "actions/cache@v4", FromTag),
            ("actions/cache@v4.2#".into(), "actions/cache@v4", FromTag),
            ("actions/cache@4.2.4#".into(), "actions/cache@v4", FromTag),
            ("actions/checkout/sub@v3.1.0#".into(), "actions/checkout/sub@v3", FromTag),
            ("actions/cache@4#".into(), "", Exact),
            ("actions/cache@v4.2.4-rc.1#".into(), "", Exact),
            ("actions/cache@v04.2#".into(), "", Exact),
            ("actions/cache@v5.0.0#".into(), "", Exact),
            ("actions/cache@main#".into(), "", Exact),
            (sha(""), "", Exact),
            (sha("v4.2.4"), "actions/cache@v4", FromComment),
            (sha("v4"), "actions/cache@v4", FromComment),
            (sha("tag=v4.2.4"), "actions/cache@v4", FromComment),
            (sha("v4.2.4 (pinned)"), "actions/cache@v4", FromComment),
            (sha("4.2.4"), "actions/cache@v4", FromComment),
            (sha("4"), "", Exact),
            (sha("v4 -> v5"), "", Exact),
            (sha("v4 (was v3.9.0)"), "", Exact),
            (sha("keep in sync with v4"), "", Exact),
            (sha("v4.2.4-beta.1"), "", Exact),
            (sha("v5.1.0"), "", Exact),
            (format!("actions/cache@{}#v4.2.4", &SHA[..12]), "", Exact),
            (format!("example/other@{SHA}#v4.2.4"), "", Exact),
            ("actions/cache@${{ matrix.v }}#".into(), "", Exact),
        ] {
            let (uses, comment) = case.split_once('#').unwrap();
            let mut src = format!("uses: {uses}");
            if !comment.is_empty() {
                src += &format!(" # {comment}");
            }
            let idx = CommentIndex::new(&format!("{src}\n"));
            let s = Str { value: uses.to_string(), pos: Pos::new(1, 7), ..Default::default() };
            let got = resolve_popular_spec(&UsesRef::parse(uses), Some(&s), Some(&idx), known);
            if want.is_empty() {
                assert_eq!(got, None, "{case}");
            } else {
                let got = got.unwrap_or_else(|| panic!("{case}"));
                assert_eq!((got.key.as_str(), got.source), (want, source), "{case}");
            }
        }
    }

    #[test]
    fn comment_versions() {
        let r = UsesRef::parse("actions/checkout/sub/@0400d5f644dc74513175e3cd8d07132dd4860809");
        assert_eq!(comment_version_at(" v4.1.0 pinned", None), Some(("v4.1.0".into(), 1, 7)));
        assert_eq!(comment_version_at("Tag: `v4`", None), Some(("v4".into(), 6, 8)));
        assert_eq!(comment_version_at("ratchet:actions/checkout/sub@v4", Some(&r)), Some(("v4".into(), 29, 31)));
        assert_eq!(comment_version_at("ratchet:actions/checkout@v4", Some(&r)), None);
        assert_eq!(comment_version_at("ratchet:actions/checkout/sub@v4", None), None);
        assert_eq!(comment_version("main"), None);
        assert_eq!(comment_version("v\u{0664}"), None);
        assert_eq!(ratchet_slug(&r), "actions/checkout/sub");
        let p = PopularSpec { key: "a/b@v4".into(), source: FromComment, comment: "v4.2".into() };
        assert_eq!(
            p.describe("a/b@x"),
            "\"a/b@x\" (checked as \"a/b@v4\": the version comment \"# v4.2\" says so, and nothing verifies the comment)"
        );
        assert!(known_popular_action("actions/checkout@v4"));
        assert!(!known_popular_action("actions/checkout@v999"));
    }
    use PopularRefSource::FromComment;
}
