//! online_pin.go: the fix which pins an action or a reusable workflow referenced by a tag to the commit of the tag.
//! The scanning of the value and the reasons are shared with the rules (`support::scan`, `support::pin_fix`).

use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Error, Fix, NoFixCode, TextEdit};
use jactionlint_github::OnlineSession;
use jactionlint_github::names::{valid_git_ref_name, valid_github_owner, valid_github_repo};
use jactionlint_github::session::short_sha;
use jactionlint_rules::support::pin_fix::{PinFixError, judgment_err, no_fix_of, shape_err};
use jactionlint_rules::support::pin_version::specific_version_tag;
use jactionlint_rules::support::popular::comment_version_at;
use jactionlint_rules::support::scan::{line_starts, scan_uses_value};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef, classify_ref};

use super::{Cfg, Linter, or_default};
use crate::project::Project;

/// `actionsLockPath`.
const ACTIONS_LOCK_PATH: &str = ".github/workflows/actions.lock";

impl Linter {
    /// `attachPinFixes`: gives the "unpinned-uses" findings of actions and reusable workflows referenced by a tag the
    /// fix which pins them to the commit the tag points to, with the tag name as a comment:
    ///
    /// ```text
    /// uses: actions/checkout@v4
    /// uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2
    /// ```
    ///
    /// The comment names the most specific version tag which points to the commit (see `specific_version_tag`), so
    /// that it stays true when the moving tag "v4" is moved on. The option "short-pin-comment" writes the tag as it
    /// was written instead. A ref which is not a version is written as it is.
    ///
    /// It needs GitHub to resolve the tag, so it exists only with the online checks (`sess`); without them the
    /// findings only get the reason why they have no fix. The fix is safe, and so offered, only when the result is the
    /// same code that runs today: the ref is the name of a tag of the repository and no branch has the same name. A
    /// branch, an abbreviated SHA or a ref unknown to GitHub gets no fix, and neither does a line this cannot edit
    /// without guessing (a comment which does not mention the ref, or other content after the value).
    pub(crate) fn attach_pin_fixes(
        &self,
        sess: Option<&OnlineSession>,
        cfg: &Cfg,
        src: &[u8],
        errs: &mut [Error],
        locked: bool,
    ) {
        let short = or_default(cfg).rule_option_bool("unpinned-uses", "short-pin-comment").unwrap_or(false);
        let mut starts: Option<Vec<usize>> = None;
        for e in errs.iter_mut() {
            if e.id != "unpinned-uses" || e.fix.is_some() || e.no_fix.is_some() || e.line == 0 || e.column == 0 {
                continue;
            }
            let starts = starts.get_or_insert_with(|| line_starts(src));
            if e.line > starts.len() {
                continue;
            }
            match pin_fix(sess, src, starts[e.line - 1], e.column, short, locked) {
                Ok(fix) => e.fix = Some(fix),
                Err(err) => {
                    self.debug(&format!("No fix for the error at line {}: {err}", e.line));
                    e.no_fix = Some(no_fix_of(&err));
                }
            }
        }
    }

    /// `lockListsWorkflow`: whether the Actions lock file of the project holds the file to itself: a workflow which it
    /// lists, or an action which a workflow that it lists runs.
    pub(crate) fn lock_lists_workflow(&self, project: Option<&Project>, file: &str) -> bool {
        let Some(project) = project else { return false };
        let Some(lock) = self.actions_lock_of(project).filter(|l| l.usable()) else { return false };
        if self.is_action_file(file) {
            let graph = self.call_graph_of(project);
            return self.lock_workflows_of(project, graph.get(), file).iter().any(|k| lock.lists_workflow(k));
        }
        let key =
            jactionlint_rules::rules::actions_lock::workflow_key_of(project.root_dir(), &self.abs_file_path(file));
        lock.lists_workflow(&key)
    }
}

/// `pinFix`: the fix for the `uses:` value which starts at the column (1-based, in characters) of the line that
/// starts at `line_start`. With `short` the comment names the tag as written and not the most specific one. With
/// `locked` the workflow is held to the Actions lock file, which a commit SHA in `uses:` can fail.
pub fn pin_fix(
    sess: Option<&OnlineSession>,
    src: &[u8],
    line_start: usize,
    col: usize,
    short: bool,
    locked: bool,
) -> Result<Fix, PinFixError> {
    let v = scan_uses_value(src, line_start, col)?;
    let spec = v.spec.as_str();

    let r = UsesRef::parse(spec);
    if r.dynamic
        || (r.kind != UsesKind::Action && r.kind != UsesKind::ReusableWorkflow)
        || (r.ref_kind != RefKind::SemverTag && r.ref_kind != RefKind::Other)
    {
        return Err(shape_err(format!(
            "{} is not an action or workflow referenced by a symbolic ref, so there is no tag to resolve",
            go_quote(spec)
        )));
    }
    if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
        return Err(shape_err(format!("{} is not a GitHub repository", go_quote(spec))));
    }

    if locked && r.kind == UsesKind::Action {
        // The lock file pins the version, which the runner checks against the entry of this ref. A commit SHA in
        // `uses:` is a different ref which has no entry (or one that was never checked), so the workflow would stop
        // matching the lock file. See "GitHub Actions lock file" in docs/checks.md.
        return Err(judgment_err(format!(
            "the workflow is listed in {ACTIONS_LOCK_PATH}, which pins the version: a commit SHA written in uses: can fail the lock check, so add the entry with `gh actions-lock` instead"
        )));
    }

    let Some(sess) = sess else {
        return Err(PinFixError::new(
            NoFixCode::OnlineRequired,
            "pinning needs GitHub to resolve the tag, run with --online to enable the fix",
        ));
    };
    let (sha, is_tag) = sess.tag_commit(&r.owner, &r.repo, &r.reference)?;
    if !is_tag {
        return Err(judgment_err(format!(
            "{} is not a tag of {}/{}, so what it points to can change: choose the version to pin",
            go_quote(&r.reference),
            r.owner,
            r.repo
        )));
    }
    let (_, is_branch) = sess.branch_commit(&r.owner, &r.repo, &r.reference)?;
    if is_branch {
        return Err(judgment_err(format!(
            "{} is both a branch and a tag of {}/{}: choose which one to pin",
            go_quote(&r.reference),
            r.owner,
            r.repo
        )));
    }
    if sha.len() != 40 || classify_ref(&sha, true, false) != RefKind::FullSha {
        return Err(judgment_err(format!("{} does not resolve to a commit SHA", go_quote(&r.reference))));
    }

    // What follows the value on the line
    let rest = String::from_utf8_lossy(&v.line[v.token_end..]);
    let rest = rest.trim(); // `unicode.IsSpace` is the White_Space of `char::is_whitespace`
    let ref_start = line_start + v.value_start + spec.find('@').map_or(0, |i| i + 1);
    let mut ref_end = line_start + v.value_end;
    let mut new_text = sha.clone();
    if rest.is_empty() {
        // No comment: name the tag in one, as Dependabot and Renovate do. The edit also covers the closing quote, so
        // that the comment lands after it, and the white space at the end of the line.
        ref_end = line_start + v.line.len();
        if v.quote != 0 {
            new_text.push(v.quote as char);
        }
        new_text.push_str(" # ");
        new_text.push_str(&pin_comment_version(sess, &r, &sha, short));
    } else if let Some(c) = rest.strip_prefix('#')
        && comment_names_ref(c, &r)
    {
        // The comment already names the version
    } else {
        return Err(shape_err("the line has other content after the value, or a comment which does not name the ref"));
    }
    Ok(Fix {
        description: format!("Pin {}/{}@{} to commit {}", r.owner, r.repo, r.reference, short_sha(&sha)),
        unsafe_: false,
        edits: vec![TextEdit { start: ref_start, end: ref_end, new_text }],
    })
}

/// `commentNamesRef`: whether the comment names the ref as its version, in the form of the bots ("# v4",
/// "# tag=v4") or of ratchet ("# ratchet:actions/checkout@v4").
fn comment_names_ref(comment: &str, r: &UsesRef) -> bool {
    comment_version_at(comment, Some(r)).is_some_and(|(v, _, _)| v == r.reference)
}

/// `pinCommentVersion`: the version to name in the comment of the pin of the tag: the most specific version tag of
/// the commit, else the tag as it was written.
pub(crate) fn pin_comment_version(sess: &OnlineSession, r: &UsesRef, sha: &str, short: bool) -> String {
    if short || r.ref_kind != RefKind::SemverTag {
        return r.reference.clone();
    }
    match sess.tags(&r.owner, &r.repo) {
        // With more tags than were read the most specific one may be missing, and a less specific one from the partial
        // list would be a comment that still moves: the tag is named as it was written
        Ok(idx) if !idx.truncated => specific_version_tag(idx.tags_of(sha), &r.reference),
        _ => None,
    }
    .unwrap_or_else(|| r.reference.clone())
}
