//! Findings, as `Error` in error.go.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use crate::Severity;

/// A finding of the parser or a rule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Error {
    pub message: String,
    pub filepath: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in Unicode code points.
    pub column: usize,
    /// The line of the end of the region; the same as `line` unless the region spans several lines.
    pub end_line: usize,
    /// The column just after the end of the region on `end_line`, in code points: one character at column 5 ends
    /// at 6. When a rule does not say where the region ends, the linter fills in the end of the token at `line` and
    /// `column`.
    pub end_column: usize,
    /// The legacy group of the finding, usually the name of the rule which found it. The golden files print it.
    pub kind: String,
    /// The stable identifier of the diagnostic, such as `unpinned-uses`.
    pub id: String,
    /// How serious the finding is: the level of the rule in the configuration, or its default level.
    pub severity: Severity,
    /// The URL of the documentation of the diagnostic; empty for custom rules.
    pub doc_url: String,
    /// An automatic correction, when the finding can be fixed mechanically.
    pub fix: Option<Fix>,
    /// Why a finding which the rule could fix has no fix. `None` when `fix` is set and for advice-only findings.
    pub no_fix: Option<NoFix>,
    /// Whether the baseline accepts the finding. Only the SARIF log (as suppressed results) and the summary format
    /// see such findings.
    pub baselined: bool,
    /// The events which trigger the workflow of the finding, sorted. Set only with the finding context.
    pub events: Vec<String>,
    /// The permissions of the token of the job of the finding: scope to `read`, `write` or `none`, `*` for
    /// `read-all` and `write-all`, and `*` at `none` for an empty mapping. Set only with the finding context.
    pub permissions: BTreeMap<String, String>,
    /// The rule ID of the finding before its audit was merged into `id` (see the renamed rules), which ignores
    /// written with the old ID match.
    pub retired_id: String,
}

/// An automatic correction for an [`Error`]: edits to a single file which do not overlap.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fix {
    /// What applying the fix does, such as "Add timeout-minutes".
    pub description: String,
    /// Whether the fix may change the behavior of the workflow. Unsafe fixes are applied only on request and are
    /// not in the SARIF log.
    pub unsafe_: bool,
    pub edits: Vec<TextEdit>,
}

impl Fix {
    /// `validFor`: whether every edit is inside the source and none overlap.
    pub fn valid_for(&self, src: &[u8]) -> bool {
        if self.edits.is_empty() {
            return false;
        }
        let mut edits = self.edits.clone();
        edits.sort_by_key(|e| (e.start, e.end));
        let mut prev_end = 0;
        for (i, e) in edits.iter().enumerate() {
            if e.end < e.start || e.end > src.len() || (i > 0 && e.start < prev_end) {
                return false;
            }
            prev_end = e.end;
        }
        true
    }
}

/// Replaces the bytes in `start..end` of a file with `new_text`. `start == end` inserts, and an empty `new_text`
/// deletes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub new_text: String,
}

/// `editsConflict`: whether two edits cannot be applied together. Identical edits do not conflict, since tools
/// apply them once.
pub fn edits_conflict(a: &TextEdit, b: &TextEdit) -> bool {
    if a == b {
        return false;
    }
    let (a, b) = if a.start > b.start { (b, a) } else { (a, b) };
    b.start < a.end || (b.start == a.start && (a.end == a.start || b.end == b.start))
}

/// `editSet`: edits which do not conflict with each other, ordered by start and then by end, so that whether another
/// edit conflicts with one of them is found without looking at all of them. Edits which start at one offset are
/// identical or come from one fix: insertions there and at most one replacement, which is last as it ends furthest.
#[derive(Default)]
pub struct EditSet {
    sorted: Vec<TextEdit>,
}

impl EditSet {
    pub fn find(&self, start: usize) -> usize {
        self.sorted.partition_point(|e| e.start < start)
    }

    pub fn has(&self, e: &TextEdit) -> bool {
        self.sorted[self.find(e.start)..].iter().take_while(|s| s.start == e.start).any(|s| s == e)
    }

    pub fn conflicts(&self, e: &TextEdit) -> bool {
        if self.has(e) {
            return false;
        }
        let mut i = self.find(e.start);
        // The edits are disjoint, so only the one just before can reach into e: of the edits which start where it
        // does, the one which ends furthest (v2 inserts each edit first among them, so an insertion of a fix could
        // hide its replacement here)
        if i > 0 && edits_conflict(&self.sorted[i - 1], e) {
            return true;
        }
        // Every edit which starts inside e, or where e starts, conflicts (the identical edit is excluded above)
        while i < self.sorted.len() && self.sorted[i].start < e.end.max(e.start + 1) {
            if edits_conflict(&self.sorted[i], e) {
                return true;
            }
            i += 1;
        }
        false
    }

    pub fn add(&mut self, e: &TextEdit) {
        if !self.has(e) {
            let i = self.sorted.partition_point(|s| (s.start, s.end) <= (e.start, e.end));
            self.sorted.insert(i, e.clone());
        }
    }
}

/// Why a finding has no [`Fix`] although its rule can fix such findings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoFix {
    pub code: NoFixCode,
    /// The explanation, such as "set the missing-timeout option default-minutes to enable the fix"
    pub reason: String,
    /// The rule option to configure, as `rule-id.option`, for [`NoFixCode::OptionRequired`] and
    /// [`NoFixCode::OptionInvalid`]
    pub option: String,
}

/// The machine-readable reason of a [`NoFix`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoFixCode {
    /// A rule option must be configured first
    OptionRequired,
    /// The option has a value which the fix cannot use
    OptionInvalid,
    /// The fix needs a lookup on GitHub and the online checks are off
    OnlineRequired,
    /// The online checks are on but the lookup failed
    LookupFailed,
    /// The fix cannot edit the source the way it is written
    UnsupportedShape,
    /// The right change needs a decision of a person, or an automatic change would not be safe
    NeedsJudgment,
    /// A fix exists but may change the behavior of the workflow (the SARIF log has no unsafe fixes)
    UnsafeEdit,
    /// A fix exists but overlaps the fix of another finding of the same SARIF log
    EditConflict,
    /// A fix is attached but its edits do not fit the source
    InvalidEdit,
}

impl NoFixCode {
    pub fn as_str(self) -> &'static str {
        match self {
            NoFixCode::OptionRequired => "option-required",
            NoFixCode::OptionInvalid => "option-invalid",
            NoFixCode::OnlineRequired => "online-required",
            NoFixCode::LookupFailed => "lookup-failed",
            NoFixCode::UnsupportedShape => "unsupported-shape",
            NoFixCode::NeedsJudgment => "needs-judgment",
            NoFixCode::UnsafeEdit => "unsafe-edit",
            NoFixCode::EditConflict => "edit-conflict",
            NoFixCode::InvalidEdit => "invalid-edit",
        }
    }
}

impl Error {
    pub fn new(kind: &str, id: &str, line: usize, column: usize, message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            line,
            column,
            kind: kind.to_string(),
            id: id.to_string(),
            ..Default::default()
        }
    }

    /// The name which the command prints in brackets (`label` in error.go): the rule ID, which the configuration,
    /// `--ignore` and the ignore comments accept, or the kind for a finding without one.
    pub fn label(&self) -> &str {
        if self.id.is_empty() { &self.kind } else { &self.id }
    }
}

impl fmt::Display for Error {
    /// The one-line form of `Error.Error()` in Go, which the golden files of testdata use.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: {} [{}]", self.filepath, self.line, self.column, self.message, self.kind)
    }
}

impl std::error::Error for Error {}

/// The order of the findings in the output (`compareErrors` in error.go): by file, position, message and fix.
pub fn compare(a: &Error, b: &Error) -> Ordering {
    a.filepath
        .cmp(&b.filepath)
        .then(a.line.cmp(&b.line))
        .then(a.column.cmp(&b.column))
        .then_with(|| a.message.cmp(&b.message))
        .then_with(|| compare_fixes(a.fix.as_ref(), b.fix.as_ref()))
}

/// `compareErrorFixes`: orders the fixes of findings which are the same otherwise, so that their order, and the
/// duplicate which is kept, does not depend on the order the jobs were checked in. A step can be in several jobs
/// through a YAML alias, and each job decides on its own whether the fix is safe. A finding with a fix comes
/// before one without, and an unsafe fix first of all: it is the one to keep, because applying the fix changes
/// the step for every job.
fn compare_fixes(l: Option<&Fix>, r: Option<&Fix>) -> Ordering {
    let (l, r) = match (l, r) {
        (None, None) => return Ordering::Equal,
        (None, Some(_)) => return Ordering::Greater,
        (Some(_), None) => return Ordering::Less,
        (Some(l), Some(r)) => (l, r),
    };
    r.unsafe_
        .cmp(&l.unsafe_)
        .then_with(|| l.description.cmp(&r.description))
        .then(l.edits.len().cmp(&r.edits.len()))
        .then_with(|| {
            l.edits
                .iter()
                .zip(&r.edits)
                .map(|(a, b)| a.start.cmp(&b.start).then(a.end.cmp(&b.end)).then_with(|| a.new_text.cmp(&b.new_text)))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_which_differ_only_in_their_fix() {
        let fix = |unsafe_: bool, text: &str| Fix {
            description: "Pin".to_string(),
            unsafe_,
            edits: vec![TextEdit { start: 1, end: 2, new_text: text.to_string() }],
        };
        let with = |f: Option<Fix>| Error { fix: f, ..Error::new("k", "id", 1, 1, "m") };
        let mut errs =
            [with(None), with(Some(fix(false, "b"))), with(Some(fix(false, "a"))), with(Some(fix(true, "z")))];
        errs.sort_by(compare);
        let order: Vec<_> =
            errs.iter().map(|e| e.fix.as_ref().map(|f| (f.unsafe_, f.edits[0].new_text.as_str()))).collect();
        assert_eq!(order, [Some((true, "z")), Some((false, "a")), Some((false, "b")), None]);
    }

    /// `TestFixValidFor` of diagnostic_test.go (a negative offset cannot be written in Rust).
    #[test]
    fn fix_valid_for() {
        let src = b"0123456789";
        let edit = |start, end, t: &str| TextEdit { start, end, new_text: t.to_string() };
        let fix = |edits: Vec<TextEdit>| Fix { edits, ..Default::default() };
        let tests = [
            ("no edit", fix(vec![]), false),
            ("insert", fix(vec![edit(3, 3, "x")]), true),
            ("delete", fix(vec![edit(3, 5, "")]), true),
            ("whole file", fix(vec![edit(0, 10, "x")]), true),
            ("out of range", fix(vec![edit(3, 11, "x")]), false),
            ("reversed", fix(vec![edit(5, 3, "x")]), false),
            ("adjacent", fix(vec![edit(4, 6, "x"), edit(2, 4, "y")]), true),
            ("overlap", fix(vec![edit(2, 5, "x"), edit(4, 6, "y")]), false),
        ];
        for (name, f, want) in tests {
            assert_eq!(f.valid_for(src), want, "{name}");
        }
        let e = Error { filepath: "f".into(), kind: "k".into(), ..Error::new("k", "", 1, 2, "m") };
        assert!(e.to_string().contains("[k]"), "the one-line form must keep showing the kind");
    }

    /// `TestDuplicateErrorsKeepTheUnsafeFixWhateverTheOrder` of error_test.go: of the same finding with fixes which
    /// differ only in whether they are safe, sorting and removing the duplicates as the linter does keeps the unsafe
    /// one.
    #[test]
    fn duplicate_errors_keep_the_unsafe_fix_whatever_the_order() {
        let mk = |unsafe_: bool| Error {
            filepath: "a.yml".into(),
            fix: Some(Fix {
                description: "d".into(),
                unsafe_,
                edits: vec![TextEdit { start: 1, end: 1, new_text: "x".into() }],
            }),
            ..Error::new("", "", 3, 4, "m")
        };
        for order in [[false, true, false], [true, false, false], [false, false, true]] {
            let mut errs: Vec<Error> = order.iter().map(|u| mk(*u)).collect();
            errs.sort_by(compare);
            errs.dedup_by(|a, b| {
                a.filepath == b.filepath && a.line == b.line && a.column == b.column && a.message == b.message
            });
            assert!(errs.len() == 1 && errs[0].fix.as_ref().unwrap().unsafe_, "order {order:?}: {errs:?}");
        }
    }
}
