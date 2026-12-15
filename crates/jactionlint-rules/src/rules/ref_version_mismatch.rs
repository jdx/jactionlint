//! The port of rule_ref_version_mismatch.go: a hash-pinned action whose version comment names another version than
//! the pinned commit is. Dependabot and Renovate keep the "# v4.2.2" comment of a pinned action up to date; a comment
//! that went stale makes them skip it and misleads the readers.
//!
//! The finding carries an unsafe fix, which rewrites the version in the comment to the tag of the pinned commit. It is
//! unsafe because what the mismatch means is not known: the comment may be stale, or the SHA may be wrong (replaced by
//! hand, or by an attacker). The commit is what runs, so the fix believes the commit, but a person has to confirm that
//! is the one meant.

use std::sync::Arc;

use jactionlint_core::gofmt::{go_quote, quotes};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_github::OnlineSession;
use jactionlint_github::session::short_sha;
use jactionlint_workflow::uses::{RefKind, is_semver_tag};

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};
use crate::support::pin_version::{has_v_prefix, pick_version_tag};
use crate::support::popular::comment_version_at;
use crate::support::source::SourceIndex;

const ID: &str = "ref-version-mismatch";

/// `RuleRefVersionMismatch`. The source of the file is needed to attach the fix.
pub struct RefVersionMismatch {
    src: Vec<u8>,
    idx: Option<SourceIndex>,
}

impl OnlineCheck for RefVersionMismatch {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            if s.r.ref_kind != RefKind::FullSha {
                continue;
            }
            let Some(comment) = &s.comment else { continue };
            let Some((mut version, _, _)) = comment_version_at(&comment.text, Some(&s.r)) else {
                continue; // A comment about something else
            };
            let sha = s.r.reference.to_lowercase();
            let idx = match sess.tags(&s.r.owner, &s.r.repo) {
                Ok(i) => i,
                Err(e) => {
                    s.skipped(base, "the tags", &e);
                    continue;
                }
            };
            let tagged = idx.tags_of(&sha);
            if has_version(tagged, &version) {
                continue;
            }

            // The commit is not tagged with the version of the comment. Does the tag of that name exist, and where?
            let mut at = None;
            let mut failed = false;
            for name in version_spellings(&version) {
                match sess.tag_commit(&s.r.owner, &s.r.repo, &name) {
                    Err(e) => {
                        s.skipped(base, &format!("the tag {name}"), &e);
                        failed = true;
                        break;
                    }
                    Ok((c, true)) => {
                        at = Some(c);
                        version = name;
                        break;
                    }
                    Ok(_) => {}
                }
            }
            if failed || sess.stopped().is_some() {
                continue; // The lookup did not work: say nothing rather than guess
            }
            if at.as_deref() == Some(sha.as_str()) {
                continue; // The list of tags was incomplete
            }

            let problem = match &at {
                Some(c) => format!("tag {} points to commit {}", go_quote(&version), short_sha(c)),
                None => format!("{} has no tag {}", s.repo_slug(), go_quote(&version)),
            };
            let hint = if tagged.is_empty() {
                "the pinned commit has no tag".to_string()
            } else {
                format!("the pinned commit is tagged {}", quotes(tagged))
            };
            let msg = format!(
                "the version comment {} does not match the commit pinned in {} {}: {problem}, but {hint}. either the comment is stale or the SHA is wrong, so check which one is meant: update the comment, or pin the commit of the version you mean",
                go_quote(&format!("# {}", comment.text)),
                s.what(),
                go_quote(&s.r.raw),
            );
            // attachFix: the fix which rewrites the version of the comment to the tag of the pinned commit, or why
            // there is none
            match self.fix_for(s, tagged, idx.truncated) {
                Ok(fix) => base.report_with_fix(ID, s.pos, msg, Some(fix)),
                Err(why) => {
                    base.report_id(ID, s.pos, msg);
                    base.no_fix_last(why);
                }
            }
        }
    }
}

impl RefVersionMismatch {
    /// `fixFor`.
    fn fix_for(&mut self, s: &UsesSite, tagged: &[String], truncated: bool) -> Result<Fix, NoFix> {
        let no_fix = |code: NoFixCode, why: String| NoFix { code, reason: why, option: String::new() };
        let shape = |why: &str| no_fix(NoFixCode::UnsupportedShape, why.to_string());
        let judgment = |why: String| no_fix(NoFixCode::NeedsJudgment, why);
        let comment = s.comment.as_ref().expect("a finding of the rule has a comment");
        let Some((version, vs, ve)) = comment_version_at(&comment.text, Some(&s.r)) else {
            return Err(shape("the version in the comment cannot be located"));
        };
        if truncated {
            return Err(judgment("the repository has more tags than were read, so the tag of the pinned commit may be missing: check the version of the commit and update the comment".into()));
        }
        if tagged.is_empty() {
            return Err(judgment("the pinned commit has no tag, so there is no version to write: pin the commit of a release, or remove the comment".into()));
        }
        let Some(tag) = pick_version_tag(tagged, "", has_v_prefix(&version)) else {
            if !tagged.iter().any(|n| is_semver_tag(n)) {
                return Err(judgment(format!(
                    "the pinned commit has no version tag (it is tagged {}): name the version in the comment yourself",
                    quotes(tagged)
                )));
            }
            return Err(judgment(format!(
                "the pinned commit has several versions of the same specificity ({}): choose the one to name in the comment",
                quotes(tagged)
            )));
        };

        let idx = self.idx.get_or_insert_with(|| SourceIndex::new(&self.src));
        let src = &self.src;
        let hash = match idx.offset(comment.line, comment.column) {
            Some(h) if h < src.len() && src[h] == b'#' => h,
            _ => return Err(shape("the comment cannot be located in the file")),
        };
        let line_end = idx.line_end(comment.line);
        let raw = &src[hash + 1..line_end];
        let lead = go_space_prefix_len(raw);
        let start = hash + 1 + lead + vs;
        if !raw[lead..].starts_with(comment.text.as_bytes())
            || src.get(start..hash + 1 + lead + ve) != Some(version.as_bytes())
        {
            return Err(shape("the comment cannot be located in the file"));
        }
        Ok(Fix {
            description: format!(
                "Change the version of the comment from {version} to {tag}, the tag of the pinned commit. Unsafe: a mismatch can also mean that the SHA is wrong, and the commit is what runs"
            ),
            unsafe_: true,
            edits: vec![TextEdit { start, end: start + version.len(), new_text: tag }],
        })
    }
}

/// The length of the white space (`unicode.IsSpace`) at the start of the bytes, as `strings.TrimLeftFunc` finds it.
/// Bytes which are not valid UTF-8 end it.
fn go_space_prefix_len(b: &[u8]) -> usize {
    let s = match std::str::from_utf8(b) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or_default(),
    };
    s.len() - s.trim_start_matches(char::is_whitespace).len()
}

/// `hasVersion`: the version of the comment is the name of one of the tags of the commit, ignoring the "v" prefix. A
/// less specific version does not cover a more specific tag: after "# v4" was written the tag v4 moved on to a newer
/// release, so the comment says nothing true about the pinned commit any more. zizmor draws the line there too.
fn has_version(tags: &[String], version: &str) -> bool {
    let v = version.trim_start_matches(['v', 'V']);
    tags.iter().any(|t| t.trim_start_matches(['v', 'V']) == v)
}

/// `versionSpellings`: the tag names a version of a comment can stand for: as written, then with or without the "v"
/// prefix.
pub fn version_spellings(v: &str) -> Vec<String> {
    let t = v.trim_start_matches(['v', 'V']);
    let mut ret = vec![v.to_string()];
    for c in [t.to_string(), format!("v{t}")] {
        if !ret.contains(&c) {
            ret.push(c);
        }
    }
    ret
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let Some(sess) = &env.online else { return Vec::new() };
    if !rule_enabled(env.config.as_deref(), ID) {
        return Vec::new();
    }
    vec![Box::new(OnlineUsesRule::new(
        ID,
        "Checks that the version comment of a hash-pinned action matches the pinned commit",
        Arc::clone(sess),
        RefVersionMismatch { src: env.src.to_vec(), idx: None },
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::popular::comment_version;
    use jactionlint_workflow::uses::UsesRef;

    #[test]
    fn spellings_and_versions() {
        assert_eq!(version_spellings("v4"), ["v4", "4"]);
        assert_eq!(version_spellings("4"), ["4", "v4"]);
        assert_eq!(version_spellings("V4"), ["V4", "4", "v4"]);
        assert!(has_version(&["v4.2.2".into()], "4.2.2"));
        assert!(!has_version(&["v4.2.2".into()], "v4"));
    }

    /// TestCommentVersion of online_test.go.
    #[test]
    fn comment_versions() {
        let tests = [
            ("v4.2.2", Some("v4.2.2")),
            (" 4.2.2 ", Some("4.2.2")),
            ("tag=v4", Some("v4")),
            ("v1.2.3 (bumped by a bot)", Some("v1.2.3")),
            ("v4.2.2-rc.1", Some("v4.2.2-rc.1")),
            ("pinned for ci", None),
            ("see issue #12", None),
            ("keep in sync with v4", None), // The version is not what the comment is about
            ("zizmor: ignore[cache-poisoning] v2", None),
            ("Tag: v4", Some("v4")),
            ("version=1.2", Some("1.2")),
            ("", None),
            ("v", None),
            ("version: 3", Some("3")),
        ];
        for (input, want) in tests {
            assert_eq!(comment_version(input).as_deref(), want, "{input:?}");
        }
    }

    /// TestCommentVersionAt of rule_ref_version_mismatch_fix_test.go.
    #[test]
    fn comment_version_spans() {
        let checkout = UsesRef::parse(&format!("actions/checkout@{}", "a".repeat(40)));
        let sub = UsesRef::parse(&format!("github/codeql-action/analyze@{}", "a".repeat(40)));
        let tests: &[(&str, Option<&UsesRef>, &str)] = &[
            ("v4.2.2", Some(&checkout), "v4.2.2"),
            ("  tag=v4 (x)", Some(&checkout), "v4"),
            ("tag= v4", Some(&checkout), "v4"),
            ("(v4)", Some(&checkout), "v4"),
            ("ratchet:actions/checkout@v4", Some(&checkout), "v4"),
            ("ratchet:github/codeql-action/analyze@v3.1.0 note", Some(&sub), "v3.1.0"),
            ("ratchet:github/codeql-action@v3", Some(&sub), ""),
            ("ratchet:actions/checkout@v4", None, ""),
            ("ratchet:exclude", Some(&checkout), ""),
            ("keep v4", Some(&checkout), ""),
        ];
        for (text, r, want) in tests {
            let got = comment_version_at(text, *r);
            match got {
                None => assert!(want.is_empty(), "{text:?}: no version, want {want:?}"),
                Some((v, s, e)) => {
                    assert_eq!(v, *want, "{text:?}");
                    assert_eq!(&text[s..e], *want, "{text:?}");
                }
            }
        }
    }
}
