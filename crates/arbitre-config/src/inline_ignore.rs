//! Inline ignore comments (inline_ignore.go): `# arbitre ignore=<pattern>,...` (or `# actionlint ignore=...`, or
//! `# jactionlint ignore=...`, the deprecated spelling of arbitre's name before v3) on a line of its own, which covers the next line of YAML and the lines nested under it, or at the end of a line,
//! which covers that line and the lines nested under it. The zizmor ignore comments of [`crate::zizmor`] are
//! entries of the same set.
//!
//! The linter parses a source with [`InlineIgnores::parse`] (and [`InlineIgnores::add_zizmor`]), drops the findings
//! with [`InlineIgnores::filter`], then reports [`InlineIgnores::unused`] and the [`InlineIgnores::errors`] of
//! invalid patterns. [`drop_fixes_changing_yaml`] checks the fixes of the unused-ignore findings.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use arbitre_core::gofmt::go_quote;
use arbitre_core::{Error, Fix, NoFix, NoFixCode, TextEdit};
use arbitre_workflow::comments::CommentIndex;

use crate::config::{Config, IgnorePattern};
use crate::goregex::GoRegexp;
use crate::ignores::{ignore_target_end, is_comment_or_blank};
use crate::registry::lookup_renamed;
use crate::zizmor::{ZizmorAlias, ZizmorScope};

/// `inlineIgnoreRe`: a comment line which suppresses findings.
static INLINE_IGNORE_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"^\s*#\s*(?:arbitre|j?actionlint)\s+ignore=(.*)$").expect("valid regexp"));

/// `trailingIgnoreRe`: the directive in a comment which follows YAML content on its line.
static TRAILING_IGNORE_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"(?:^|\s)#\s*(?:arbitre|j?actionlint)\s+ignore=(.*)$").expect("valid regexp"));

/// One pattern of an inline ignore comment, or one audit name of a zizmor ignore comment (`inlineIgnoreEntry`).
#[derive(Debug, Clone)]
pub struct InlineIgnoreEntry {
    /// The pattern. It is empty for a zizmor entry.
    pub pat: IgnorePattern,
    /// The position of the pattern in the comment.
    pub line: usize,
    pub col: usize,
    /// The pattern suppressed a finding.
    pub used: bool,
    /// The index of the comment in [`InlineIgnores`] which the pattern is written in.
    comment: Option<usize>,
    /// The audit name of an entry of a zizmor ignore comment. `targets` are the findings it stands for.
    pub zizmor: String,
    pub targets: Vec<ZizmorAlias>,
}

impl InlineIgnoreEntry {
    pub(crate) fn zizmor(line: usize, col: usize, name: &str, targets: Vec<ZizmorAlias>) -> InlineIgnoreEntry {
        InlineIgnoreEntry {
            pat: empty_pattern(),
            line,
            col,
            used: false,
            comment: None,
            zizmor: name.to_string(),
            targets,
        }
    }

    /// `match`: whether the entry stands for the finding.
    pub fn matches(&self, err: &Error) -> bool {
        if !self.zizmor.is_empty() {
            return self.targets.iter().any(|t| t.id == err.id && t.selects(&err.message));
        }
        self.pat.matches(err)
    }
}

fn empty_pattern() -> IgnorePattern {
    IgnorePattern { id: String::new(), regexp: None, retired: String::new() }
}

/// A comment line with `ignore=` (`ignoreComment`). Its offsets let unused-ignore remove the patterns which did
/// nothing.
#[derive(Debug, Clone)]
struct IgnoreComment {
    /// The bytes of the whole line, with its terminator, or of the directive at the end of a line.
    line_start: usize,
    line_end: usize,
    /// The bytes of the text after `ignore=`.
    val_start: usize,
    val_end: usize,
    segs: Vec<IgnoreSeg>,
}

/// One part of the list in a comment. `entry` is `None` when the part is empty or invalid.
#[derive(Debug, Clone)]
struct IgnoreSeg {
    text: String,
    entry: Option<usize>,
}

/// One set of ignore entries effective for the findings in the lines `start..=end` (`inlineIgnore`).
#[derive(Debug, Clone, Default)]
pub struct InlineIgnore {
    pub start: usize,
    pub end: usize,
    /// Indexes into [`InlineIgnores::entries`].
    pub entries: Vec<usize>,
    /// The line of a zizmor ignore comment, which also applies to the findings whose region contains it. 0 for the
    /// comments of arbitre.
    pub comment_line: usize,
    /// The regions in which a zizmor comment ignores the findings of some rules.
    pub scopes: Vec<ZizmorScope>,
}

impl InlineIgnore {
    /// `covers`: whether the ignore applies to the lines of the finding.
    pub fn covers(&self, err: &Error) -> bool {
        if self.start <= err.line && err.line <= self.end {
            return true;
        }
        if self.comment_line > 0 && err.line <= self.comment_line && self.comment_line <= err.end_line.max(err.line) {
            return true;
        }
        self.scopes.iter().any(|sc| sc.covers(err))
    }
}

/// The inline ignores of a source.
#[derive(Debug, Clone, Default)]
pub struct InlineIgnores {
    pub ignores: Vec<InlineIgnore>,
    /// The entries of the comments which have nothing to apply to, such as a comment at the end of the file.
    pub orphans: Vec<usize>,
    pub entries: Vec<InlineIgnoreEntry>,
    comments: Vec<IgnoreComment>,
    /// The invalid-ignore-comment findings: patterns which are invalid regular expressions.
    pub errors: Vec<Error>,
    /// The lines of the comments written `# jactionlint ignore=`, with the name of arbitre before v3. They work as
    /// `# arbitre ignore=`, and the linter warns that the spelling is deprecated.
    pub legacy: Vec<usize>,
}

/// `splitIgnoreList`: the comma-separated patterns. Commas inside (), [] and {} or escaped with a backslash do not
/// separate patterns, so that regular expressions like `a{1,2}` work.
pub fn split_ignore_list(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let mut ret = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = if depth > 0 { depth - 1 } else { 0 },
            b',' if depth == 0 => {
                ret.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    ret.push(&s[start..]);
    ret
}

/// `byteOffsetOfColumn`: the byte offset of a 1-based column counted in characters.
pub(crate) fn byte_offset_of_column(line: &str, col: usize) -> usize {
    line.char_indices().nth(col.saturating_sub(1)).map(|(i, _)| i).unwrap_or(line.len())
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// The lines of the source without their terminators (`splitSourceLines`).
pub(crate) fn split_source_lines(src: &str) -> Vec<&str> {
    src.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// `noFixIgnoreComment`.
fn no_fix_ignore_comment() -> NoFix {
    NoFix {
        code: NoFixCode::UnsupportedShape,
        reason: "removing the comment would change what the YAML file means, or its text cannot be found in the file. remove it by hand".to_string(),
        option: String::new(),
    }
}

impl InlineIgnores {
    /// `parseInlineIgnoresWithOrphans`: the `# arbitre ignore=...` comments of the source.
    pub fn parse(src: &str) -> InlineIgnores {
        let mut out = InlineIgnores::default();
        if !src.contains("actionlint") && !src.contains("arbitre") {
            return out;
        }
        let raw: Vec<&str> = src.split('\n').collect();
        let mut starts = vec![0usize; raw.len() + 1];
        for (i, l) in raw.iter().enumerate() {
            starts[i + 1] = starts[i] + l.len() + 1;
        }
        let lines: Vec<&str> = raw.iter().map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        let comments = CommentIndex::new(src);
        let mut pending: Vec<usize> = Vec::new();

        for (i, line) in lines.iter().enumerate() {
            let (_, blank) = is_comment_or_blank(line);
            if blank {
                continue;
            }
            // Only a real YAML comment on a line of its own is a directive
            if comments.at(i + 1).is_some_and(|c| !c.inline) {
                let Some(m) = INLINE_IGNORE_RE.regex().captures(line) else { continue };
                let from = line.find("ignore=").map(|p| p + "ignore=".len()).unwrap_or(0);
                let dir_start = line.find('#').unwrap_or(0);
                let list = m.get(1).map(|g| g.as_str()).unwrap_or("");
                let end = starts[i + 1].min(src.len());
                out.add_directive(&mut pending, &starts, i, line, dir_start, from, list, starts[i], end);
                continue;
            }
            // A comment at the end of a line with content applies to this line, together with the comments above
            if let Some(c) =
                comments.inline(i + 1).filter(|c| c.text.contains("actionlint") || c.text.contains("arbitre"))
            {
                let hash = byte_offset_of_column(line, c.column);
                let rest = &line[hash..];
                if let Some(caps) = TRAILING_IGNORE_RE.regex().captures(rest) {
                    let whole = caps.get(0).expect("match");
                    let g = caps.get(1).expect("group");
                    let mut dir_start = hash + whole.start();
                    if !rest[whole.start()..].starts_with('#') {
                        dir_start += 1; // the match starts with the white space before '#'
                    }
                    // Deleting the directive takes the white space before it, but not the comment before it
                    let lb = line.as_bytes();
                    let mut del_start = dir_start;
                    while del_start > 0 && (lb[del_start - 1] == b' ' || lb[del_start - 1] == b'\t') {
                        del_start -= 1;
                    }
                    out.add_directive(
                        &mut pending,
                        &starts,
                        i,
                        line,
                        dir_start,
                        hash + g.start(),
                        g.as_str(),
                        starts[i] + del_start,
                        starts[i] + line.len(),
                    );
                }
            }
            if pending.is_empty() {
                continue;
            }
            // This line is the target
            let end = ignore_target_end(&lines, i);
            out.ignores.push(InlineIgnore {
                start: i + 1,
                end,
                entries: std::mem::take(&mut pending),
                ..Default::default()
            });
        }
        out.orphans = pending;
        out
    }

    /// `addDirective`: the entries of the text after `ignore=`. `dir_start` is the byte offset in the line of the `#`
    /// starting the directive, `from` the one of the list, and the comment owns the bytes `del_start..del_end` of the
    /// file when it is deleted as a whole.
    #[allow(clippy::too_many_arguments)]
    fn add_directive(
        &mut self,
        pending: &mut Vec<usize>,
        starts: &[usize],
        i: usize,
        line: &str,
        dir_start: usize,
        mut from: usize,
        list: &str,
        del_start: usize,
        del_end: usize,
    ) {
        let after = &line[dir_start..];
        // The name follows the '#' and the white space after it
        let name = after.len() - after[1..].trim_start().len();
        if after[name..].starts_with("jactionlint") {
            self.legacy.push(i + 1);
        }
        let col = chars(&line[..dir_start + name]) + 1;
        let ci = self.comments.len();
        let mut cm = IgnoreComment {
            line_start: del_start,
            line_end: del_end,
            val_start: starts[i] + from,
            val_end: starts[i] + from + list.len(),
            segs: Vec::new(),
        };
        for raw in split_ignore_list(list) {
            let p = raw.trim();
            if p.is_empty() {
                from += raw.len() + 1;
                cm.segs.push(IgnoreSeg { text: String::new(), entry: None });
                continue;
            }
            let lead = raw.len() - raw.trim_start_matches([' ', '\t']).len();
            let pat_col = chars(&line[..from]) + 1 + chars(&raw[..lead]);
            from += raw.len() + 1;
            match IgnorePattern::parse(p) {
                Err(e) => {
                    self.errors.push(Error {
                        message: format!("invalid regular expression {} in inline ignore comment: {e}", go_quote(p)),
                        line: i + 1,
                        column: col,
                        kind: "syntax-check".to_string(),
                        id: "invalid-ignore-comment".to_string(),
                        ..Default::default()
                    });
                    cm.segs.push(IgnoreSeg { text: p.to_string(), entry: None });
                }
                Ok(pat) => {
                    let ei = self.entries.len();
                    self.entries.push(InlineIgnoreEntry {
                        pat,
                        line: i + 1,
                        col: pat_col,
                        used: false,
                        comment: Some(ci),
                        zizmor: String::new(),
                        targets: Vec::new(),
                    });
                    cm.segs.push(IgnoreSeg { text: p.to_string(), entry: Some(ei) });
                    pending.push(ei);
                }
            }
        }
        self.comments.push(cm);
    }

    /// Adds the zizmor ignore comments of the source (`parseZizmorIgnores`).
    pub fn add_zizmor(&mut self, src: &str) {
        for (mut ig, entries) in crate::zizmor::parse_zizmor_ignores(src) {
            for e in entries {
                ig.entries.push(self.entries.len());
                self.entries.push(e);
            }
            self.ignores.push(ig);
        }
    }

    /// `filterInlineIgnores`: the findings which no ignore suppresses. The entries which suppressed one are marked
    /// as used.
    pub fn filter(&mut self, errs: Vec<Error>) -> Vec<Error> {
        if self.ignores.is_empty() {
            return errs;
        }
        let mut kept = Vec::with_capacity(errs.len());
        for err in errs {
            let mut ignored = false;
            for ig in &self.ignores {
                if !ig.covers(&err) {
                    continue;
                }
                for &e in &ig.entries {
                    if self.entries[e].matches(&err) {
                        self.entries[e].used = true;
                        ignored = true;
                    }
                }
            }
            if !ignored {
                kept.push(err);
            }
        }
        kept
    }

    /// Whether the entry is reported as unused: it did nothing and could have done something.
    fn stale(&self, e: &InlineIgnoreEntry, cfg: &Config, online: bool, skipped: &BTreeSet<String>) -> bool {
        if e.used {
            return false;
        }
        if !e.zizmor.is_empty() {
            // A comment of another tool, which may still run: reported only on request, as a leftover of a
            // migration, and then only for an audit which maps onto a rule that is on
            if cfg.rule_option_bool("unused-ignore", "zizmor") != Some(true) {
                return false;
            }
            return e.targets.iter().any(|t| cfg.rule_runs(&t.id, online) && !skipped.contains(&t.id));
        }
        if let Some(rr) = lookup_renamed(&e.pat.retired)
            && rr.option == "pedantic"
            && !cfg.audit_pedantic(rr.id)
        {
            return false; // the findings of the retired ID are not reported without the pedantic option
        }
        e.pat.id.is_empty() || (cfg.rule_runs(&e.pat.id, online) && !skipped.contains(&e.pat.id))
    }

    /// `unusedInlineIgnores`: an unused-ignore finding for each pattern which suppressed nothing. A pattern of a rule
    /// which is off, of an online rule while the online checks are off, or of a rule which could not be created for
    /// the file (`skipped`), is not reported.
    pub fn unused(&self, cfg: &Config, online: bool, skipped: &BTreeSet<String>) -> Vec<Error> {
        let stale: Vec<bool> = self.entries.iter().map(|e| self.stale(e, cfg, online, skipped)).collect();
        let mut errs = Vec::new();
        let mut report = |ei: usize, what: &str| {
            if !stale[ei] {
                return;
            }
            let e = &self.entries[ei];
            let msg = if e.zizmor.is_empty() {
                format!("ignore pattern {} {what}. remove it", go_quote(&e.pat.to_string()))
            } else {
                format!("zizmor ignore comment for {} {what}. remove it", go_quote(&e.zizmor))
            };
            let fix = e.comment.map(|c| self.remove_stale(c, &stale));
            errs.push(Error {
                message: msg,
                line: e.line,
                column: e.col,
                kind: "ignore".to_string(),
                id: "unused-ignore".to_string(),
                no_fix: if fix.is_none() { Some(no_fix_ignore_comment()) } else { None },
                fix,
                ..Default::default()
            });
        };
        for ig in &self.ignores {
            for &e in &ig.entries {
                report(e, "did not suppress any error");
            }
        }
        for &e in &self.orphans {
            report(e, "is not followed by any line to apply to");
        }
        errs
    }

    /// `removeStale`: the fix removing the stale patterns of the comment. The comment is deleted when nothing else
    /// is left in it; otherwise the list is rewritten with the remaining patterns.
    fn remove_stale(&self, ci: usize, stale: &[bool]) -> Fix {
        let c = &self.comments[ci];
        let kept: Vec<&str> = c
            .segs
            .iter()
            .filter(|s| !(s.text.is_empty() || s.entry.is_some_and(|e| stale[e])))
            .map(|s| s.text.as_str())
            .collect();
        if kept.is_empty() {
            return Fix {
                description: "Remove the unused ignore comment".to_string(),
                unsafe_: false,
                edits: vec![TextEdit { start: c.line_start, end: c.line_end, new_text: String::new() }],
            };
        }
        Fix {
            description: "Remove the unused ignore patterns".to_string(),
            unsafe_: false,
            edits: vec![TextEdit { start: c.val_start, end: c.val_end, new_text: kept.join(",") }],
        }
    }
}

/// Applies the fixes of the findings to the source, as `applyFixes` with the unsafe mode: the result and how many
/// fixes were applied.
pub type ApplyFixes = dyn Fn(&str, &[&Error]) -> (String, usize);

/// `dropFixesChangingYAML`: removes the fixes which would change what the YAML file means, which removing a comment
/// does only in odd places (the middle of a multi-line plain scalar). `apply` applies the fixes of the findings to
/// the source (as `applyFixes` with the unsafe mode) and returns the result and how many were applied. All the fixes
/// are tried together first; only when that changes the file are they split in halves.
pub fn drop_fixes_changing_yaml(src: &str, errs: &mut [Error], apply: &ApplyFixes) {
    let with_fix: Vec<usize> = (0..errs.len()).filter(|&i| errs[i].fix.is_some()).collect();
    if !with_fix.is_empty() {
        match crate::zizmor::yaml_data(src) {
            None => {
                for &i in &with_fix {
                    errs[i].fix = None;
                }
            }
            Some(before) => {
                let mut drop = Vec::new();
                check_fixes(src, errs, &with_fix, &before, apply, &mut drop);
                for i in drop {
                    errs[i].fix = None;
                }
            }
        }
    }
    for e in errs.iter_mut() {
        if e.fix.is_none() && e.no_fix.is_none() {
            e.no_fix = Some(no_fix_ignore_comment());
        }
    }
}

fn check_fixes(
    src: &str,
    errs: &[Error],
    set: &[usize],
    before: &crate::construct::Any,
    apply: &ApplyFixes,
    drop: &mut Vec<usize>,
) {
    let refs: Vec<&Error> = set.iter().map(|&i| &errs[i]).collect();
    let (out, n) = apply(src, &refs);
    if n == set.len() && crate::zizmor::yaml_data(&out).as_ref() == Some(before) {
        return;
    }
    if set.len() == 1 {
        drop.push(set[0]);
        return;
    }
    let mid = set.len() / 2;
    check_fixes(src, errs, &set[..mid], before, apply, drop);
    check_fixes(src, errs, &set[mid..], before, apply, drop);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(ig: &InlineIgnores) -> Vec<(usize, usize)> {
        ig.ignores.iter().map(|i| (i.start, i.end)).collect()
    }

    #[test]
    fn split_list() {
        let tests: &[(&str, &[&str])] = &[
            ("a", &["a"]),
            ("a, b", &["a", " b"]),
            ("a{1,2},b", &["a{1,2}", "b"]),
            ("(a,b)|[,],c", &["(a,b)|[,]", "c"]),
            (r"a\,b,c", &[r"a\,b", "c"]),
            ("", &[""]),
            (r"a\", &[r"a\"]),
        ];
        for (s, want) in tests {
            assert_eq!(split_ignore_list(s), *want, "{s:?}");
        }
    }

    #[test]
    fn range() {
        let src = "a:\r\n  # arbitre ignore=x\r\n  - run: |\r\n      line\r\n\r\n      line\r\n  - run: y\r\n  # arbitre ignore=z\r\nb: 1\r\n";
        let ig = InlineIgnores::parse(src);
        assert!(ig.errors.is_empty());
        assert_eq!(ranges(&ig), [(3, 6), (9, 9)]);
    }

    #[test]
    fn same_indent_sequence() {
        let src = "jobs:\n  t:\n    # arbitre ignore=x\n    steps:\n    - run: a\n    - run: |\n        b\n    timeout-minutes: 1\n";
        assert_eq!(ranges(&InlineIgnores::parse(src)), [(4, 7)]);
        let src = "steps:\n- # arbitre ignore=x\n  run: a\n- run: b\n";
        assert_eq!(ranges(&InlineIgnores::parse(src)), [(2, 3)]);
        let src = "steps:\n  # arbitre ignore=x\n  - run: a\n  - run: b\n";
        assert_eq!(ranges(&InlineIgnores::parse(src)), [(3, 3)]);
    }

    #[test]
    fn comment_inside_block() {
        let src = "# arbitre ignore=x\na:\n  b: 1\n# a comment at column 0\n  c: 2\nd: 3\n";
        assert_eq!(ranges(&InlineIgnores::parse(src)), [(2, 5)]);
    }

    #[test]
    fn no_panic() {
        for s in ["", "# arbitre ignore=", "# arbitre ignore=,,", "# arbitre ignore=a", "\n\n# arbitre ignore=a\n"] {
            InlineIgnores::parse(s);
        }
    }

    #[test]
    fn both_names() {
        let src = "a:\n  # actionlint ignore=x\n  b: 1\n  # arbitre ignore=y\n  c: 2\n";
        let ig = InlineIgnores::parse(src);
        assert_eq!(ranges(&ig), [(3, 3), (5, 5)]);
        assert!(ig.legacy.is_empty());
    }

    /// `# jactionlint ignore=`, the spelling of the name before v3, works as `# arbitre ignore=`, and its lines are
    /// recorded for the deprecation warning.
    #[test]
    fn legacy_name() {
        let src = "a:\n  # jactionlint ignore=x\n  b: 1\n  c: 2 #jactionlint ignore=y\n  d: 3 # arbitre ignore=z\n";
        let ig = InlineIgnores::parse(src);
        assert_eq!(ranges(&ig), [(3, 3), (4, 4), (5, 5)]);
        assert_eq!(ig.legacy, [2, 4]);
        let cols: Vec<usize> = ig.entries.iter().map(|e| e.col).collect();
        assert_eq!(cols, [24, 28, 25]);
        let ig = InlineIgnores::parse("# jactionlint ignore=(\nb: 1\n");
        assert_eq!(ig.errors[0].column, 3);
    }

    #[test]
    fn invalid_pattern_column() {
        for c in ["# arbitre ignore=(", "# actionlint ignore=(", "# jactionlint ignore=("] {
            let ig = InlineIgnores::parse(&format!("{c}\nb: 1\n"));
            assert_eq!(ig.errors.len(), 1, "{c}");
            assert_eq!(ig.errors[0].column, 3, "{c}");
        }
    }

    #[test]
    fn trailing() {
        let tests: &[(&str, usize, usize, usize)] = &[
            ("a:\n  b: 1 # arbitre ignore=x\n  c: 2\n", 2, 2, 0),
            ("a:  # arbitre ignore=x\n  b: 1\n  c: 2\nd: 3\n", 1, 3, 0),
            ("steps:\n  - uses: a/b@v1 # arbitre ignore=x\n    with:\n      k: v\n  - run: y\n", 2, 4, 0),
            ("steps:\n  - uses: a/b@sha # v1.2.3 # arbitre ignore=x\n  - run: y\n", 2, 2, 0),
            ("steps:\n  - run: a # actionlint ignore=x\n", 2, 2, 0),
            ("steps:\n  - run: a #arbitre ignore=x\n", 2, 2, 0),
            ("steps:\n  - run: \"a # arbitre ignore=x\"\n", 0, 0, 0),
            ("steps:\n  - run: 'a # arbitre ignore=x'\n", 0, 0, 0),
            ("steps:\n  - run: a#arbitre ignore=x\n", 0, 0, 0),
            ("steps:\n  - run: |\n      echo a # arbitre ignore=x\n", 0, 0, 0),
            ("steps:\n  - run: a # please do not arbitre ignore=x\n", 0, 0, 0),
            ("steps:\n  - run: a # arbitre ignore=(\n", 0, 0, 1),
            ("steps:\n  - name: \"héllo wörld\" # arbitre ignore=x\n", 2, 2, 0),
            ("steps:\r\n  - run: a # arbitre ignore=x\r\n  - run: b\r\n", 2, 2, 0),
            ("steps: [a, b] # arbitre ignore=x\nother: 1\n", 1, 1, 0),
        ];
        for &(src, start, end, nerr) in tests {
            let ig = InlineIgnores::parse(src);
            assert_eq!(ig.errors.len(), nerr, "{src:?}");
            if start == 0 {
                assert!(ig.ignores.is_empty(), "{src:?}");
                continue;
            }
            assert_eq!(ranges(&ig), [(start, end)], "{src:?}");
            assert_eq!(ig.ignores[0].entries.len(), 1);
            assert_eq!(ig.entries[ig.ignores[0].entries[0]].pat.to_string(), "x");
        }
    }

    #[test]
    fn trailing_and_above() {
        let src = "steps:\n  # arbitre ignore=a\n  - run: x # arbitre ignore=b\n  - run: y\n";
        let ig = InlineIgnores::parse(src);
        assert!(ig.errors.is_empty());
        assert_eq!(ranges(&ig), [(3, 3)]);
        assert_eq!(ig.ignores[0].entries.len(), 2);
    }

    #[test]
    fn trailing_pattern_positions() {
        let ig = InlineIgnores::parse("steps:\n  - run: a # v1 # arbitre ignore=aa, bb\n");
        let e = &ig.entries;
        assert_eq!((e[0].line, e[0].col, e[1].col), (2, 34, 38));
    }

    #[test]
    fn own_line_directive_needs_real_comment() {
        let tests: &[(&str, usize, usize, usize)] = &[
            ("steps:\n  # arbitre ignore=x\n  - run: echo\n", 1, 3, 0),
            ("steps:\n  - run: |\n      # arbitre ignore=x\n      echo a\n", 0, 0, 0),
            ("steps:\n  - run: |\n      # arbitre ignore=x\n      echo a\n  # arbitre ignore=y\n  - run: b\n", 1, 6, 0),
            ("a: \"x\n  # arbitre ignore=x\n  y\"\nb: 1\n", 0, 0, 0),
            ("steps:\n  - run: echo\n  # arbitre ignore=x\n", 0, 0, 1),
        ];
        for &(src, n, start, orphans) in tests {
            let ig = InlineIgnores::parse(src);
            assert!(ig.errors.is_empty());
            assert_eq!((ig.ignores.len(), ig.orphans.len()), (n, orphans), "{src:?}");
            if n == 1 {
                assert_eq!(ig.ignores[0].start, start, "{src:?}");
            }
        }
    }

    /// Applies the edits of the fixes like `applyFixes`: identical edits once, overlapping ones not.
    fn apply(src: &str, errs: &[&Error]) -> (String, usize) {
        let mut edits: Vec<&TextEdit> = Vec::new();
        for e in errs {
            for ed in &e.fix.as_ref().unwrap().edits {
                if !edits.contains(&ed) {
                    edits.push(ed);
                }
            }
        }
        edits.sort_by_key(|e| e.start);
        let mut out = String::new();
        let mut at = 0;
        for e in edits {
            out.push_str(&src[at..e.start]);
            out.push_str(&e.new_text);
            at = e.end;
        }
        out.push_str(&src[at..]);
        (out, errs.len())
    }

    #[test]
    fn unused_trailing_fix() {
        let head =
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n";
        let tests = [
            ("      - uses: actions/checkout@v4 # arbitre ignore=missing-timeout", "      - uses: actions/checkout@v4"),
            (
                "      - uses: actions/checkout@v4 # v4 # arbitre ignore=missing-timeout",
                "      - uses: actions/checkout@v4 # v4",
            ),
            (
                "      - uses: actions/checkout@v4 # arbitre ignore=missing-timeout,unpinned-uses",
                "      - uses: actions/checkout@v4 # arbitre ignore=unpinned-uses",
            ),
        ];
        let mut cfg = Config::default();
        cfg.profile = Some(crate::registry::Profile::Pedantic);
        for (line, want) in tests {
            let src = format!("{head}{line}\n");
            let mut ig = InlineIgnores::parse(&src);
            // unpinned-uses reports the step; missing-timeout reports nothing since the job has a timeout
            let finding =
                Error { id: "unpinned-uses".into(), message: "m".into(), line: 8, column: 9, ..Default::default() };
            ig.filter(vec![finding]);
            let mut unused = ig.unused(&cfg, false, &BTreeSet::new());
            assert_eq!(unused.len(), 1, "{line}");
            drop_fixes_changing_yaml(&src, &mut unused, &apply);
            let refs: Vec<&Error> = unused.iter().collect();
            let (out, _) = apply(&src, &refs);
            assert_eq!(out, format!("{head}{want}\n"));
        }
    }

    /// testdata/err/inline_ignore.yaml with the findings the rules report there: which are dropped, and which
    /// findings about the comments come out (testdata/err/inline_ignore.out).
    #[test]
    fn testdata_inline_ignore() {
        let src = "on:\n  push:\n\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      # actionlint ignore=undefined variable\n      - run: echo '${{ foo }}'\n      # ERROR: a pattern which does not match is not ignored\n      # actionlint ignore=this does not match\n      - run: echo '${{ bar }}'\n      # ERROR: the comment applies only to the next step\n      - run: echo '${{ baz }}'\n      # a comment at the end of the line applies to the step\n      - run: echo '${{ qux }}' # actionlint ignore=undefined variable\n      # ERROR: invalid regular expression\n      # actionlint ignore=undefined variable (\n      - run: echo '${{ quux }}'\n      # ERROR: nothing to apply to\n      # actionlint ignore=undefined variable\n";
        let avail = "available variables are \"env\", \"github\", \"inputs\", \"job\", \"matrix\", \"needs\", \"runner\", \"secrets\", \"steps\", \"strategy\", \"vars\"";
        let finding = |line: usize, name: &str| Error {
            message: format!("undefined variable \"{name}\". {avail}"),
            line,
            column: 24,
            kind: "expression".into(),
            id: "expression".into(),
            ..Default::default()
        };
        let input =
            vec![finding(9, "foo"), finding(12, "bar"), finding(14, "baz"), finding(16, "qux"), finding(19, "quux")];
        let mut ig = InlineIgnores::parse(src);
        let left = ig.filter(input);
        let lines: Vec<(usize, &str)> = left.iter().map(|e| (e.line, e.message.as_str())).collect();
        assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), [12, 14, 19]);
        assert_eq!(ig.errors.len(), 1);
        let e = &ig.errors[0];
        assert_eq!(
            format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.kind),
            "18:9: invalid regular expression \"undefined variable (\" in inline ignore comment: error parsing regexp: missing closing ): `undefined variable (` [syntax-check]"
        );
        // Under the pedantic profile, unused-ignore reports the patterns which did nothing
        let mut cfg = Config::default();
        cfg.profile = Some(crate::registry::Profile::Pedantic);
        let unused: Vec<String> = ig
            .unused(&cfg, false, &BTreeSet::new())
            .iter()
            .map(|e| format!("{}:{}: {}", e.line, e.column, e.message))
            .collect();
        assert_eq!(
            unused,
            [
                "11:27: ignore pattern \"this does not match\" did not suppress any error. remove it",
                "21:27: ignore pattern \"undefined variable\" is not followed by any line to apply to. remove it",
            ]
        );
    }
}
