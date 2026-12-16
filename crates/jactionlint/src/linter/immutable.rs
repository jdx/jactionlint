//! online_immutable.go: the tags of immutable GitHub releases, which the policy "immutable-release" of
//! `unpinned-uses` accepts with the online checks.

use jactionlint_core::Error;
use jactionlint_github::OnlineSession;
use jactionlint_rules::support::github::{valid_git_ref_name, valid_github_owner, valid_github_repo};
use jactionlint_rules::support::scan::{line_starts, rune_width};
use jactionlint_rules::support::unpinned_uses::{UsesPolicy, uses_policy_for};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};

use super::{Cfg, Linter};

impl Linter {
    /// `acceptImmutableReleases`: drops the "unpinned-uses" findings of the actions whose policy is
    /// "immutable-release" and whose ref is the tag of an immutable GitHub release. GitHub locks the tag of such a
    /// release (it cannot be moved or deleted) and its assets, so the tag is as good as a commit SHA for as long as the
    /// release exists.
    ///
    /// It needs GitHub to tell, so it does nothing without the online checks: then the policy is hash-pin. The tag is
    /// accepted only when the tag has a published release which says "immutable": true, and no branch has the name of
    /// the tag, because `uses: owner/repo@v1.2.3` would be ambiguous: a branch can be pushed by whoever can write to
    /// the repository, whatever the release says.
    ///
    /// A moving tag (`v4`), a tag of a release which is not immutable (the setting is for the releases published after
    /// it was turned on), a branch, a ref which is not looked up and a lookup which fails keep the finding. The lookups
    /// are the release of each tag and the branch of the same name, once for each in the run.
    pub(crate) fn accept_immutable_releases(&self, cfg: &Cfg, src: &[u8], errs: Vec<Error>) -> Vec<Error> {
        let Some(c) = cfg else { return errs };
        if !c.rule_enabled("unpinned-uses") {
            return errs;
        }
        let policies = c.rule_option_string_map("unpinned-uses", "policies").unwrap_or_default();
        if !policies.values().any(|p| p == "immutable-release") {
            return errs;
        }
        let Ok(Some(sess)) = self.online_session(cfg) else { return errs };
        let mut starts: Option<Vec<usize>> = None;
        let mut kept = Vec::with_capacity(errs.len());
        for e in errs {
            if e.id == "unpinned-uses" && e.line > 0 && e.column > 0 {
                let starts = starts.get_or_insert_with(|| line_starts(src));
                if e.line <= starts.len()
                    && let Some(r) = uses_ref_at(src, starts[e.line - 1], e.column)
                    && uses_policy_for(&policies, &r) == UsesPolicy::ImmutableRelease
                    && self.is_immutable_release(&sess, &r)
                {
                    continue;
                }
            }
            kept.push(e);
        }
        kept
    }

    /// `isImmutableRelease`: whether the ref of the `uses:` value is the tag of an immutable release, and not also a
    /// branch.
    fn is_immutable_release(&self, sess: &OnlineSession, r: &UsesRef) -> bool {
        if r.dynamic
            || (r.kind != UsesKind::Action && r.kind != UsesKind::ReusableWorkflow)
            || (r.ref_kind != RefKind::SemverTag && r.ref_kind != RefKind::Other)
        {
            return false;
        }
        if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
            return false;
        }
        let rel = match sess.release(&r.owner, &r.repo, &r.reference) {
            Ok(rel) => rel,
            Err(e) => {
                self.debug(&format!("{}: not accepted as an immutable release: {e}", r.raw));
                return false;
            }
        };
        if !rel.immutable {
            self.debug(&format!("{}: the release is not immutable", r.raw));
            return false;
        }
        match sess.branch_commit(&r.owner, &r.repo, &r.reference) {
            Err(e) => {
                self.debug(&format!("{}: not accepted as an immutable release: {e}", r.raw));
                false
            }
            Ok((_, true)) => {
                self.debug(&format!("{}: a branch has the name of the tag", r.raw));
                false
            }
            Ok(_) => true,
        }
    }
}

/// `usesRefAt`: parses the `uses:` value which starts at the column (1-based, in characters) of the line that starts
/// at `line_start`: plain or quoted, on that line. It returns `None` for anything else.
pub(crate) fn uses_ref_at(src: &[u8], line_start: usize, col: usize) -> Option<UsesRef> {
    let rest = &src[line_start..];
    let line = rest.iter().position(|b| *b == b'\n').map_or(rest, |i| &rest[..i]);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let mut off = 0;
    for _ in 1..col {
        if off >= line.len() {
            return None;
        }
        off += rune_width(&line[off..]);
    }
    let spec = if off < line.len() && line[off] == b'\'' {
        // A single-quoted scalar writes a quote as two: `'o/r@v1.2.3''x'` is the tag v1.2.3'x, not v1.2.3. v2 stops
        // at the first quote, so it looked up another tag than the one the workflow uses.
        let mut spec = Vec::new();
        let mut i = off + 1;
        loop {
            match *line.get(i)? {
                b'\'' if line.get(i + 1) == Some(&b'\'') => {
                    spec.push(b'\'');
                    i += 2;
                }
                b'\'' => break,
                b => {
                    spec.push(b);
                    i += 1;
                }
            }
        }
        spec
    } else if off < line.len() && line[off] == b'"' {
        // A double-quoted scalar escapes with a backslash, which is refused below, so the first quote ends it
        let start = off + 1;
        let i = line[start..].iter().position(|b| *b == b'"')?;
        line[start..start + i].to_vec()
    } else {
        // A plain scalar ends where a comment starts, at a `#` after a space or a tab, without the blanks in front.
        // A `#` inside the value is part of it: `o/r@v1.2.3#x` is not the tag v1.2.3. v2 stops at every `#` and blank.
        let mut e = off;
        while e < line.len() && !(line[e] == b'#' && e > off && matches!(line[e - 1], b' ' | b'\t')) {
            e += 1;
        }
        while e > off && matches!(line[e - 1], b' ' | b'\t') {
            e -= 1;
        }
        line[off..e].to_vec()
    };
    let spec = String::from_utf8_lossy(&spec);
    if spec.is_empty() || spec.contains(['\\', '{', '}', '[', ']', ',']) {
        return None;
    }
    Some(UsesRef::parse(&spec))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestUsesRefAt`.
    #[test]
    fn uses_ref_at_go_cases() {
        let src = b"steps:\n  - uses: o/r@v1\n  - uses: \"o/r@v2\" # c\n  - uses: 'o/r@v3\n  - uses: ${{ x }}\n  - uses: \xc3\xa9 o/r@v4\n";
        let starts = line_starts(src);
        for (line, col, want) in [(2, 11, "o/r@v1"), (3, 11, "o/r@v2"), (4, 11, ""), (5, 11, "")] {
            let got = uses_ref_at(src, starts[line - 1], col).map(|r| r.raw).unwrap_or_default();
            assert_eq!(got, want, "line {line}");
        }
        assert!(uses_ref_at(src, starts[1], 200).is_none(), "a column outside the line");
        // YAML keeps a `#` that no blank precedes, and the blanks inside a plain scalar
        let src = b"steps:\n  - uses: o/r@v1.2.3#x # c\n  - uses: o/r@v1 x\t# c\n  - uses: o/r@v2 \r\n";
        let starts = line_starts(src);
        for (line, want) in [(2, "o/r@v1.2.3#x"), (3, "o/r@v1 x"), (4, "o/r@v2")] {
            let got = uses_ref_at(src, starts[line - 1], 11).map(|r| r.raw).unwrap_or_default();
            assert_eq!(got, want, "line {line}");
        }
    }

    #[test]
    fn uses_ref_at_plain_and_quoted() {
        let src = b"steps:\n  - uses: a/b@v1 # c\n  - uses: \"a/b@v2\"\n  - uses: 'x/y@v3'\r\n  - uses: \"a/b\n";
        let starts = line_starts(src);
        assert_eq!(uses_ref_at(src, starts[1], 11).map(|r| r.raw), Some("a/b@v1".to_string()));
        assert_eq!(uses_ref_at(src, starts[2], 11).map(|r| r.raw), Some("a/b@v2".to_string()));
        assert_eq!(uses_ref_at(src, starts[3], 11).map(|r| r.raw), Some("x/y@v3".to_string()));
        // An unterminated quote, a column past the end of the line and an empty value
        assert!(uses_ref_at(src, starts[4], 11).is_none());
        assert!(uses_ref_at(src, starts[1], 99).is_none());
        assert!(uses_ref_at(src, starts[0], 7).is_none());
        // A single-quoted value writes a quote as two, which is part of the ref
        let src = b"- uses: 'o/r@v1.2.3''test'\n- uses: 'o/r@v1''' # c\n- uses: 'o/r@v1''\n- uses: ''\n";
        let starts = line_starts(src);
        assert_eq!(uses_ref_at(src, starts[0], 9).map(|r| r.reference), Some("v1.2.3'test".to_string()));
        assert_eq!(uses_ref_at(src, starts[1], 9).map(|r| r.raw), Some("o/r@v1'".to_string()));
        assert!(uses_ref_at(src, starts[2], 9).is_none(), "an unterminated quote");
        assert!(uses_ref_at(src, starts[3], 9).is_none(), "an empty value");
        // A flow mapping is not a `uses:` value
        assert!(uses_ref_at(b"{uses: a/b@v1}", 0, 1).is_none());
        // The column counts characters
        let src = "- n: \u{e9}\u{e9} a/b@v1".as_bytes();
        assert_eq!(uses_ref_at(src, 0, 9).map(|r| r.raw), Some("a/b@v1".to_string()));
    }
}
