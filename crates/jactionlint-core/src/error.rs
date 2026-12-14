//! Findings, as `Error` in error.go.

use std::cmp::Ordering;
use std::fmt;

/// A finding of the parser or a rule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Error {
    pub message: String,
    pub filepath: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in Unicode code points.
    pub column: usize,
    /// The legacy group of the finding, usually the name of the rule which found it. The golden files print it.
    pub kind: String,
    /// The stable identifier of the diagnostic, such as `unpinned-uses`.
    pub id: String,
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

/// The order of the findings in the output (`compareErrors` in error.go): by file, position and message.
pub fn compare(a: &Error, b: &Error) -> Ordering {
    a.filepath
        .cmp(&b.filepath)
        .then(a.line.cmp(&b.line))
        .then(a.column.cmp(&b.column))
        .then_with(|| a.message.cmp(&b.message))
}
