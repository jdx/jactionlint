//! The output formats of `--format` (format.go, format_summary.go and the printing parts of error.go).
//!
//! The command builds a [`Printer`] from `--format` and its options with [`Printer::new`] before it lints, so that a
//! wrong format fails early (exit status 2). After linting it hands the [`FileResult`] of each file and the
//! [`RunInfo`] of the run to [`Printer::print`]. Every format but templates writes the same bytes as v2.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote, quotes};

pub mod fingerprint;
pub mod json;
pub mod pretty;
#[rustfmt::skip]
mod runewidth_table;
pub mod sarif;
pub mod source;
pub(crate) mod summary;
pub mod template;
pub mod width;

use json::{Encoding, Json, Object, encode};
use pretty::{Color, TemplateFields, fix_status_line, paint, pretty_print, template_fields};
use source::LineIndex;
pub use template::TemplateFormatter;

/// The text format, the default: each finding with the line of its source and an indicator under the region.
pub const FORMAT_TEXT: &str = "text";
/// One line per finding, without the source.
pub const FORMAT_ONELINE: &str = "oneline";
/// A JSON array of the findings.
pub const FORMAT_JSON: &str = "json";
/// One JSON object per finding per line (JSON Lines).
pub const FORMAT_JSONL: &str = "jsonl";
/// A SARIF 2.1.0 log.
pub const FORMAT_SARIF: &str = "sarif";
/// `file:line:col: severity: message [id]`, like GCC.
pub const FORMAT_GCC: &str = "gcc";
/// The counts of the findings per rule and per file, new and baselined ones apart.
pub const FORMAT_SUMMARY: &str = "summary";
/// GitHub Actions workflow commands which annotate the files in the pull request.
pub const FORMAT_GITHUB: &str = "github";

/// The formats which are not templates, in the order of the message of a wrong format (`nativeFormats`).
pub const NATIVE_FORMATS: &[&str] =
    &[FORMAT_TEXT, FORMAT_ONELINE, FORMAT_JSON, FORMAT_JSONL, FORMAT_SARIF, FORMAT_GCC, FORMAT_GITHUB, FORMAT_SUMMARY];

/// `isTemplateFormat`: whether the format is a template instead of one of the native formats. A Tera template has
/// `{{ }}` or `{% %}`.
pub fn is_template_format(format: &str) -> bool {
    !format.is_empty() && !NATIVE_FORMATS.contains(&format) && (format.contains("{{") || format.contains("{%"))
}

/// The result of linting one file (`fileResult`).
#[derive(Clone, Debug, Default)]
pub struct FileResult {
    /// The path of the file as it was given to the linter; empty for content which did not come from a file
    pub file: String,
    /// The path shown in the findings: relative to the working directory when possible
    pub path: String,
    pub src: Vec<u8>,
    /// The findings to report, without the ones the baseline accepts
    pub errs: Vec<Error>,
    /// The findings which the baseline accepts
    pub baselined: Vec<Error>,
    /// Whether this result stands for the baseline file itself. Its `stale` are the entries which match nothing,
    /// and `errs` has them only with `--baseline-check`.
    pub baseline_file: bool,
    pub baseline_entries: usize,
    pub stale: Vec<Error>,
}

/// What `--changed-since` did (`ChangedInfo` in changed_since.go).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangedInfo {
    /// The revision which was asked for
    pub since: String,
    /// `lines` or `files`
    pub scope: String,
    /// How many findings were not shown because they are outside what changed
    pub hidden: usize,
}

impl ChangedInfo {
    pub fn to_json(&self) -> Json {
        Object::new().field("since", &self.since).field("scope", &self.scope).field("hidden", self.hidden).build()
    }
}

/// Whether an external tool ran (`ExternalToolStatus` in external_tools.go).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalToolStatus {
    /// `ran`, `not found` or `disabled`
    pub status: String,
    /// The command the run was configured with
    pub command: String,
    /// How many scripts the tool checked
    pub scripts: usize,
    /// How many scripts the tool would have checked if it had run
    pub skipped_scripts: usize,
}

impl ExternalToolStatus {
    pub fn to_json(&self) -> Json {
        Object::new()
            .field("status", &self.status)
            .field_unless(self.command.is_empty(), "command", &self.command)
            .field("scripts", self.scripts)
            .field_unless(self.skipped_scripts == 0, "skippedScripts", self.skipped_scripts)
            .build()
    }
}

/// What is known about the run itself, apart from the findings (`runInfo`). The SARIF log has a place for it; the
/// other formats leave it to the log of the command.
#[derive(Clone, Debug, Default)]
pub struct RunInfo {
    /// Warnings about the run, such as a deprecated key of the configuration
    pub notes: Vec<String>,
    /// The JSON of the coverage of the online checks (`OnlineCoverage`), when they were on. The online checks are
    /// ported later (step 12); they build the value.
    pub online: Option<Json>,
    /// shellcheck, pyflakes and node: did they run?
    pub tools: BTreeMap<String, ExternalToolStatus>,
    /// What `--changed-since` did, `None` when it is off
    pub changed: Option<ChangedInfo>,
}

/// A wrong `--format`. The command exits with status 2 for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatError {
    pub message: String,
    /// Whether the format is a Go template of v2, which v3 does not read
    pub go_template: bool,
}

impl FormatError {
    fn usage(message: String) -> FormatError {
        FormatError { message, go_template: false }
    }

    fn go_template(message: String) -> FormatError {
        FormatError { message, go_template: true }
    }
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FormatError {}

/// A failure while printing: a template which fails while it runs, or a write error. The second field is set when
/// the failure comes from a tag of the template which looks like a Go template of v2 (`{{ end }}`): that is a wrong
/// `--format`, for which the command exits with status 2 as it does for a v2 template which Tera does not parse.
/// Any other failure of a template exits with status 3, as in v2, even when another tag looks like v2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintError(pub String, pub bool);

impl PrintError {
    /// A failure which is not caused by the value of `--format`
    pub fn new(message: impl Into<String>) -> PrintError {
        PrintError(message.into(), false)
    }

    /// Whether the failure is a Go template of v2 in `--format` (exit status 2)
    pub fn go_template(&self) -> bool {
        self.1
    }
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PrintError {}

impl From<io::Error> for PrintError {
    fn from(e: io::Error) -> PrintError {
        PrintError::new(e.to_string())
    }
}

/// `toPascalCase`: the words of the text (runs of ASCII letters and digits) joined, each starting with an upper case
/// letter when it started with a lower case one.
pub fn to_pascal_case(s: &str) -> String {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) if f.is_ascii_lowercase() => format!("{}{}", f.to_ascii_uppercase(), c.as_str()),
                _ => w.to_string(),
            }
        })
        .collect()
}

/// The options of the command which change what a printer writes.
#[derive(Clone, Debug)]
pub struct PrinterOptions {
    /// `--oneline`: the text format without the source
    pub oneline: bool,
    /// `--sarif-hide-baselined`: the SARIF log leaves out the findings the baseline accepts instead of marking them
    /// suppressed
    pub hide_baselined: bool,
    /// `--show-doc-urls`: the URL of the documentation of the rule under each finding of the text and github formats
    pub doc_urls: bool,
    /// `--show-fix-status`: the fix of each finding, or why it has none, in the text and github formats
    pub fix_status: bool,
    /// Whether the text format has colors (`color.NoColor` is false)
    pub color: bool,
    /// The version in the SARIF log and of `getVersion()` in templates
    pub version: String,
}

impl Default for PrinterOptions {
    fn default() -> PrinterOptions {
        PrinterOptions {
            oneline: false,
            hide_baselined: false,
            doc_urls: false,
            fix_status: false,
            color: false,
            version: crate::VERSION.to_string(),
        }
    }
}

/// Prints the results of linting in one format (`printer`).
#[derive(Debug)]
pub enum Printer {
    Text { oneline: bool, doc_urls: bool, fix_status: bool, color: bool },
    Json,
    Jsonl,
    Sarif { hide_baselined: bool, version: String },
    Gcc,
    GitHub { doc_urls: bool, fix_status: bool },
    Summary,
    Template(Box<TemplateFormatter>),
}

impl Printer {
    /// `newPrinter` with `withDocURLs` and `withFixStatus`: the printer of the format. An empty format is the text
    /// format.
    pub fn new(format: &str, opts: &PrinterOptions) -> Result<Printer, FormatError> {
        let text = |oneline: bool| Printer::Text {
            oneline,
            // A line per finding stays one line
            doc_urls: opts.doc_urls && !oneline,
            fix_status: opts.fix_status && !oneline,
            color: opts.color,
        };
        Ok(match format {
            "" | FORMAT_TEXT => text(opts.oneline),
            FORMAT_ONELINE => text(true),
            FORMAT_JSON => Printer::Json,
            FORMAT_JSONL => Printer::Jsonl,
            FORMAT_SARIF => Printer::Sarif { hide_baselined: opts.hide_baselined, version: opts.version.clone() },
            FORMAT_SUMMARY => Printer::Summary,
            FORMAT_GCC => Printer::Gcc,
            FORMAT_GITHUB => Printer::GitHub { doc_urls: opts.doc_urls, fix_status: opts.fix_status },
            _ if is_template_format(format) => {
                Printer::Template(Box::new(TemplateFormatter::new(format, &opts.version)?))
            }
            _ => {
                return Err(FormatError::usage(format!(
                    "invalid format {}. available formats are {}. a Tera template which has at least one {{{{ }}}} or {{% %}} placeholder can be also used",
                    go_quote(format),
                    quotes(NATIVE_FORMATS)
                )));
            }
        })
    }

    /// `structured`: whether the format is a document which other tools parse. Then the log of the command must stay
    /// free of the messages which the document carries, since tools like hk parse stdout and stderr together.
    pub fn structured(&self) -> bool {
        matches!(self, Printer::Sarif { .. })
    }

    /// Whether the format is the text format (`textPrinter`), the only one after which the linter prints its notes.
    pub fn is_text(&self) -> bool {
        matches!(self, Printer::Text { .. })
    }

    /// The template, for the linter to register the kinds of its rules (`RegisterRule`).
    pub fn template(&self) -> Option<&TemplateFormatter> {
        match self {
            Printer::Template(t) => Some(t),
            _ => None,
        }
    }

    /// Prints the results. The notes and the rest of the run information are printed by the formats which have a
    /// place for them; the others ignore them, since the command has written them to its log already.
    pub fn print(&self, w: &mut dyn Write, results: &[FileResult], info: &RunInfo) -> Result<(), PrintError> {
        match self {
            Printer::Text { oneline, doc_urls, fix_status, color } => {
                for r in results {
                    let x = (!oneline && !r.src.is_empty()).then(|| LineIndex::new(&r.src));
                    for e in &r.errs {
                        pretty_print(w, e, x.as_ref(), *color)?;
                        if *doc_urls && !e.doc_url.is_empty() {
                            paint(w, *color, Color::Gray, &format!("  = docs: {}\n", e.doc_url))?;
                        }
                        let l = fix_status_line(e);
                        if *fix_status && !l.is_empty() {
                            paint(w, *color, Color::Gray, &format!("  = {l}\n"))?;
                        }
                    }
                }
            }
            Printer::Json => {
                let fields = all_template_fields(results).iter().map(TemplateFields::to_json).collect();
                w.write_all(encode(&Json::Array(fields), Encoding::default()).as_bytes())?;
            }
            Printer::Jsonl => {
                for f in all_template_fields(results) {
                    w.write_all(encode(&f.to_json(), Encoding::default()).as_bytes())?;
                }
            }
            Printer::Sarif { hide_baselined, version } => {
                w.write_all(sarif::print(results, info, *hide_baselined, version).as_bytes())?;
            }
            Printer::Gcc => {
                for e in results.iter().flat_map(|r| &r.errs) {
                    let sev = match e.severity {
                        jactionlint_core::Severity::Info => "note",
                        jactionlint_core::Severity::Warn => "warning",
                        _ => "error",
                    };
                    writeln!(w, "{}:{}:{}: {sev}: {} [{}]", e.filepath, e.line, e.column, e.message, e.id)?;
                }
            }
            Printer::GitHub { doc_urls, fix_status } => {
                for e in results.iter().flat_map(|r| &r.errs) {
                    w.write_all(github_command(e, *doc_urls, *fix_status).as_bytes())?;
                }
            }
            Printer::Summary => summary::print(w, results)?,
            Printer::Template(t) => {
                let out = t.print(&all_template_fields(results))?;
                w.write_all(out.as_bytes())?;
            }
        }
        Ok(())
    }
}

/// `allTemplateFields`: the fields of every finding to report.
fn all_template_fields(results: &[FileResult]) -> Vec<TemplateFields> {
    let mut fields = Vec::new();
    for r in results {
        let x = (!r.src.is_empty() && !r.errs.is_empty()).then(|| LineIndex::new(&r.src));
        fields.extend(r.errs.iter().map(|e| template_fields(e, x.as_ref())));
    }
    fields
}

/// The escaping of the data of a workflow command (`githubDataEscaper`), and of a property with `:` and `,` too.
fn github_escape(s: &str, property: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            ':' if property => out.push_str("%3A"),
            ',' if property => out.push_str("%2C"),
            c => out.push(c),
        }
    }
    out
}

/// The workflow command of a finding in the github format.
fn github_command(e: &Error, doc_urls: bool, fix_status: bool) -> String {
    let cmd = match e.severity {
        jactionlint_core::Severity::Warn => "warning",
        jactionlint_core::Severity::Info => "notice",
        _ => "error",
    };
    let path = if cfg!(windows) { e.filepath.replace('\\', "/") } else { e.filepath.clone() };
    let mut props = vec![format!("file={}", github_escape(&path, true))];
    if e.line > 0 {
        props.push(format!("line={}", e.line));
        if e.end_line > 0 {
            props.push(format!("endLine={}", e.end_line));
        }
        if e.column > 0 {
            props.push(format!("col={}", e.column));
            // GitHub takes an inclusive end column but Error::end_column is exclusive
            if e.end_column > e.column && e.end_line == e.line {
                props.push(format!("endColumn={}", e.end_column - 1));
            }
        }
    }
    props.push(format!("title={}", github_escape(&e.id, true)));
    let mut msg = e.message.clone();
    if doc_urls && !e.doc_url.is_empty() {
        msg.push_str("\ndocs: ");
        msg.push_str(&e.doc_url);
    }
    let l = fix_status_line(e);
    if fix_status && !l.is_empty() {
        msg.push('\n');
        msg.push_str(&l);
    }
    format!("::{cmd} {}::{}\n", props.join(","), github_escape(&msg, false))
}

#[cfg(test)]
mod tests;
