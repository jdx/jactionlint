//! The analysis of the shell scripts of `run:` steps for the security rules, a port of `internal/runscript` of v2.
//!
//! The scripts are parsed with [`crate::syntax`], the port of mvdan.cc/sh. [`analyze`] never panics and never
//! needs a shell: a script which is not bash/sh, or which does not parse, yields an error that callers are expected
//! to swallow (no findings, nothing shown to the user). The analyzer only describes the script. All judgement lives
//! in the rules which use it.
//!
//! # Template expressions
//!
//! `${{ }}` expressions are not shell syntax. Before parsing, each expression is replaced by a placeholder token of
//! exactly the same byte length (`X0___`), so every byte offset of the parsed text is also an offset of the original
//! script. Words are always reported with the original expression text restored, see [`Word`].
//!
//! # Positions
//!
//! Every node has a [`Loc`] with byte offsets and a line/column inside the script. [`Script::position`] maps that to
//! a position in the YAML file given the [`Origin`] of the `run:` string:
//!
//! - when the origin has a `locate` function (the AST gives one for every scalar it parsed from a file), the position
//!   is exact for every style of scalar: escapes, folded lines and block scalars are followed;
//! - otherwise literal blocks (`run: |`, `|-`, `|+`) map exactly when the indentation is known (`Origin::indent` >
//!   0), and folded blocks (`>`), plain and quoted scalars map approximately.
//!
//! # References
//!
//! The Go package links its values with pointers. Here the [`Script`] owns them in its lists, and a value refers to
//! another by its index in the list of the script: [`Command::pipeline`] is an index of [`Script::pipelines`],
//! [`Word::subs`], [`Redirect::cmd`], [`Assignment::cmd`] and the commands of a [`Stage`] are indexes of
//! [`Script::commands`], and [`Command::assigns`] and [`Command::redirects`] of [`Script::assignments`] and
//! [`Script::redirects`]. [`Command::index`] is the index of a command, to compare two of them. The words of a
//! command are shared ([`Arc`](std::sync::Arc)) between [`Command::words`], [`Command::args`], [`Command::flags`],
//! [`Command::positional`] and the packages of its [`Install`], so [`Arc::ptr_eq`](std::sync::Arc::ptr_eq) tells
//! whether two are the same word, as `==` on two `*Word` does in Go.

mod builder;
mod command;
mod exec;
mod flow;
mod install;
mod invariants;
mod publish;
mod redirect;
mod shellpipe;
mod syntax_error;
mod tools;
mod word;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub use command::{Assignment, Command, Flag};
pub use flow::{ForVar, Guard, Total};
pub use install::{Install, KIND_DYNAMIC, KIND_GIT, KIND_MODULE, KIND_PATH, KIND_REGISTRY, KIND_URL, Package};
pub use invariants::check_invariants;
pub use publish::Publish;
pub use redirect::{Heredoc, Pipeline, Redirect, Stage, Write};
pub use shellpipe::ShellPipe;
pub use syntax_error::{SyntaxProblem, syntax_error};
pub use word::Word;

use crate::syntax;

/// The error of [`analyze`]. Callers must treat every error as "no findings".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnalyzeError {
    /// The shell is not bash or sh (pwsh, cmd, python, ...): ErrUnsupportedShell.
    UnsupportedShell,
    /// The script does not parse (a `*ParseError` with the error of the parser).
    Parse(syntax::Error),
    /// The analyzer failed on the script (a `*ParseError` with "internal error: ...").
    Internal(String),
}

impl AnalyzeError {
    /// Whether the error is a `*ParseError` in v2: the script could not be parsed or analyzed.
    pub fn is_parse_error(&self) -> bool {
        !matches!(self, AnalyzeError::UnsupportedShell)
    }
}

impl fmt::Display for AnalyzeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnalyzeError::UnsupportedShell => f.write_str("runscript: unsupported shell"),
            AnalyzeError::Parse(e) => write!(f, "runscript: cannot parse script: {e}"),
            AnalyzeError::Internal(e) => write!(f, "runscript: cannot parse script: internal error: {e}"),
        }
    }
}

impl std::error::Error for AnalyzeError {}

/// SupportsShell: whether scripts run with the shell (the value of `shell:`, empty for the default) are analyzed.
/// Only bash and sh are. Note that the default shell of Windows runners is pwsh: callers which know that the job
/// runs on Windows should skip scripts without `shell:` themselves.
pub fn supports_shell(shell: &str) -> bool {
    let Some(first) = shell.split_whitespace().next() else {
        return true;
    };
    let name = match first.rfind(['/', '\\']) {
        Some(i) => &first[i + 1..],
        None => first,
    };
    let name = name.strip_suffix(".exe").unwrap_or(name);
    name == "bash" || name == "sh"
}

/// The location of a node: byte offsets into the script and a 1-based line and column (in characters) inside the
/// script, before the YAML indentation is considered. See [`Script::position`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Loc {
    /// The byte offset of the start.
    pub offset: usize,
    /// The byte offset right after the node.
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

/// A `${{ }}` expression of the script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expr {
    /// The expression without `${{`, `}}` and surrounding spaces.
    pub text: String,
    /// The expression as written, including `${{ }}`.
    pub raw: String,
    pub loc: Loc,
}

/// The result of analyzing one script.
#[derive(Clone, Debug, Default)]
pub struct Script {
    /// The analyzed script, unchanged.
    pub source: String,
    /// All `${{ }}` expressions in the script, in source order, wherever they appear (comments and heredocs
    /// included).
    pub exprs: Vec<Expr>,
    /// All simple commands in source order, including the ones in pipelines, groups, control structures, functions
    /// and command substitutions.
    pub commands: Vec<Command>,
    /// The pipelines of two or more stages.
    pub pipelines: Vec<Pipeline>,
    /// All redirections in source order, including the ones on groups, heredocs and the files `tee` writes to
    /// ([`Redirect::tee`]).
    pub redirects: Vec<Redirect>,
    /// All variable assignments (`A=1`, `A=1 cmd`, `export A=1`).
    pub assignments: Vec<Assignment>,
    /// The tests at the top level that end the script unless a variable has a checked shape.
    pub guards: Vec<Guard>,
    /// The variables that an `if` or `case` at the top level sets on every path.
    pub totals: Vec<Total>,
    /// The variables of `for` loops.
    pub for_vars: Vec<ForVar>,
    /// The names of the functions the script defines. A prefix assignment of a call to one of them (`V=x fn`) is
    /// visible in its body.
    pub funcs: Vec<String>,

    /// Byte ranges of the words of for/select lists and array assignments.
    split_words: Vec<(usize, usize)>,
    line_starts: Vec<usize>,
    /// The placeholder token of the expression with the same index; "" if none.
    tokens: Vec<String>,
    /// Start offset -> end offset of each expression.
    expr_spans: HashMap<usize, usize>,
    aliases: HashMap<String, String>,
}

/// Analyze parses a script. `shell` is the value of `shell:` (empty for the default). It returns
/// [`AnalyzeError::UnsupportedShell`] for shells other than bash and sh, and a parse error if the script does not
/// parse.
pub fn analyze(script: &str, shell: &str) -> Result<Script, AnalyzeError> {
    if !supports_shell(shell) {
        return Err(AnalyzeError::UnsupportedShell);
    }
    // v2 recovers from a panic of the parser or the analyzer and reports it as a parse error, so that a rule never
    // crashes the linter.
    match catch_unwind(AssertUnwindSafe(|| analyze_parsed(script))) {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(AnalyzeError::Internal(msg))
        }
    }
}

fn analyze_parsed(script: &str) -> Result<Script, AnalyzeError> {
    let mut s = Script { source: script.to_string(), ..Default::default() };
    s.index_lines();
    let sub = s.substitute();
    // The parser sees the script with the "\r" of each CRLF removed, so that a "\<newline>" continuation and a
    // heredoc delimiter keep their meaning. omap turns its offsets back into offsets of the original script.
    let (parsed, omap) = strip_cr(&sub);
    let f = syntax::parse(&parsed).map_err(AnalyzeError::Parse)?;
    builder::Builder::new(&mut s, omap).build(&f);
    Ok(s)
}

/// stripCR removes the "\r" of every "\r\n". It returns the text and, when something was removed, a table which maps
/// each offset of the text (and its end) to the offset in src; the table is None when src has no CRLF.
fn strip_cr(src: &str) -> (String, Option<Vec<usize>>) {
    if !src.contains("\r\n") {
        return (src.to_string(), None);
    }
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut omap = Vec::with_capacity(b.len() + 1);
    for i in 0..b.len() {
        if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' {
            continue;
        }
        out.push(b[i]);
        omap.push(i);
    }
    omap.push(b.len());
    (bytes_to_string(out), Some(omap))
}

/// The text of bytes which are UTF-8 unless a byte offset split a character, which v2 keeps as is.
pub(crate) fn bytes_to_string(b: Vec<u8>) -> String {
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// `s[start:end]` of Go for byte offsets which may split a character.
pub(crate) fn byte_slice(s: &str, start: usize, end: usize) -> String {
    match s.get(start..end) {
        Some(t) => t.to_string(),
        None => String::from_utf8_lossy(&s.as_bytes()[start..end]).into_owned(),
    }
}

/// `utf8.RuneCountInString` of the bytes of s up to `end`: a character cut by `end` counts one per byte, as invalid
/// UTF-8 does in Go.
fn rune_count(s: &str, start: usize, end: usize) -> usize {
    let mut whole = end;
    while whole > start && !s.is_char_boundary(whole) {
        whole -= 1;
    }
    let mut first = start;
    while first < whole && !s.is_char_boundary(first) {
        first += 1;
    }
    (first - start) + s[first..whole].chars().count() + (end - whole)
}

impl Script {
    /// InSplitList: whether the byte offset is inside a word of the list of a `for` or `select` loop, or of the
    /// elements of an array assignment (`a=(x y)`, `declare -a a=(x)`, `a+=(x)`). The shell splits an unquoted
    /// expansion there into the items of the list on purpose, so quoting it would change the program.
    pub fn in_split_list(&self, offset: usize) -> bool {
        self.split_words.iter().any(|&(a, b)| offset >= a && offset < b)
    }

    /// InAssignValue: whether the byte offset is inside the value of a scalar assignment (`A=x`, `A=1 cmd`, `A+=x`),
    /// where the shell does not split the value into words. The arguments of a declaration builtin (`export A=x`,
    /// `local A=x`) are not counted, and the value of an array assignment is not one: see
    /// [`Script::in_split_list`].
    pub fn in_assign_value(&self, offset: usize) -> bool {
        self.assignments.iter().any(|a| {
            !a.array
                && a.cmd.is_none_or(|c| !self.commands[c].decl)
                && a.value.as_ref().is_some_and(|v| offset >= v.loc.offset && offset < v.loc.end)
        })
    }

    fn index_lines(&mut self) {
        self.line_starts = vec![0];
        for (i, b) in self.source.bytes().enumerate() {
            if b == b'\n' {
                self.line_starts.push(i + 1);
            }
        }
    }

    /// loc builds a Loc from byte offsets.
    pub(crate) fn loc(&self, off: usize, end: usize) -> Loc {
        let n = self.source.len();
        let mut off = off;
        let mut end = end.max(off);
        if off > n {
            off = n;
        }
        if end > n {
            end = n;
        }
        let line = self.line_starts.partition_point(|&s| s <= off); // first start after off
        let start = self.line_starts[line - 1];
        Loc { offset: off, end, line, col: rune_count(&self.source, start, off) + 1 }
    }

    /// substitute replaces each `${{ }}` with a same-length placeholder, collects the expressions and returns the
    /// result.
    ///
    /// The placeholder is `X`, the decimal index of the expression and underscores up to the length of the
    /// expression, so it is a valid word on its own, unique, and recognizable again by restore. Newlines in
    /// multi-line expressions become underscores as well so that the script stays well formed; positions are
    /// computed from the original script.
    fn substitute(&mut self) -> String {
        if !self.source.contains("${{") {
            return self.source.clone();
        }
        let src = self.source.clone();
        let mut b = src.as_bytes().to_vec();
        let mut i = 0;
        while i < src.len() {
            let Some(j) = src[i..].find("${{") else {
                break;
            };
            let start = i + j;
            let Some(end) = expr_end(src.as_bytes(), start + 3) else {
                break; // unterminated, GitHub rejects this. leave it alone
            };
            let id = self.exprs.len();
            let n = end - start;
            let id_str = id.to_string();
            let mut token = if n >= 2 + id_str.len() {
                // at least one underscore so the end of the token is unambiguous
                format!("X{id_str}{}", "_".repeat(n - 1 - id_str.len()))
            } else {
                format!("X{}", "_".repeat(n - 1))
            };
            b[start..end].copy_from_slice(token.as_bytes());
            if n < 2 + id_str.len() {
                token = String::new(); // not recoverable by restore, only listed in exprs
            }
            let raw = &src[start..end];
            self.exprs.push(Expr {
                text: raw[3..raw.len() - 2].trim().to_string(),
                raw: raw.to_string(),
                loc: self.loc(start, end),
            });
            self.tokens.push(token);
            self.expr_spans.insert(start, end);
            i = end;
        }
        bytes_to_string(b)
    }

    /// restore puts the original expression text back into text derived from the placeholder-substituted source and
    /// returns the expressions (inner text) which were found.
    fn restore(&self, text: &str) -> (String, Vec<String>) {
        if self.exprs.is_empty() || !text.contains('X') {
            return (text.to_string(), Vec::new());
        }
        let t = text.as_bytes();
        let mut sb = String::new();
        let mut found = Vec::new();
        let mut last = 0;
        let mut i = 0;
        while i < t.len() {
            if t[i] != b'X' {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            while j < t.len() && t[j].is_ascii_digit() {
                j += 1;
            }
            if j == i + 1 || j - i > 7 {
                i += 1;
                continue;
            }
            let id = t[i + 1..j].iter().fold(0usize, |id, c| id * 10 + (c - b'0') as usize);
            if id >= self.tokens.len() || self.tokens[id].is_empty() || !t[i..].starts_with(self.tokens[id].as_bytes())
            {
                i += 1;
                continue;
            }
            sb.push_str(&text[last..i]);
            sb.push_str(&self.exprs[id].raw);
            found.push(self.exprs[id].text.clone());
            i += self.tokens[id].len();
            last = i;
        }
        if last == 0 {
            return (text.to_string(), Vec::new());
        }
        sb.push_str(&text[last..]);
        (sb, found)
    }

    /// Position maps a byte offset of the script to a position in the YAML file.
    pub fn position(&self, o: &Origin<'_>, offset: usize) -> Position {
        if let Some(locate) = o.locate
            && let Some((line, col)) = locate(offset)
        {
            return Position { line, col, exact: true };
        }
        let l = self.loc(offset, offset);
        o.map(l.line, l.col)
    }

    /// The command at an index of [`Script::commands`].
    pub fn command(&self, i: usize) -> &Command {
        &self.commands[i]
    }
}

/// exprEnd returns the offset after the `}}` closing an expression whose body starts at i, or None. String literals
/// ('...' with '' as the escape) may contain `}}`.
fn expr_end(src: &[u8], mut i: usize) -> Option<usize> {
    while i < src.len() {
        if src[i] == b'\'' {
            i += 1;
            while i < src.len() {
                if src[i] == b'\'' {
                    if i + 1 < src.len() && src[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
        } else if src[i..].starts_with(b"}}") {
            return Some(i + 2);
        } else {
            i += 1;
        }
    }
    None
}

/// The function of [`Origin::locate`]: maps a byte offset of the script to its line and column (in code points) in
/// the YAML file, or None when it does not know the offset.
pub type Locate<'a> = &'a dyn Fn(usize) -> Option<(usize, usize)>;

/// Where the analyzed string is in the YAML file.
#[derive(Clone, Copy, Default)]
pub struct Origin<'a> {
    /// The 1-based line of the YAML node: for a literal block the line of the `|` header.
    pub line: usize,
    /// The 1-based column of the YAML node.
    pub col: usize,
    /// Whether the string is a literal block scalar (`|`).
    pub literal: bool,
    /// The number of spaces the YAML parser stripped from each content line of the literal block, 0 if unknown.
    pub indent: usize,
    /// Whether the string is a quoted scalar.
    pub quoted: bool,
    /// Maps a byte offset of the script to its line and column (in code points) in the YAML file, following the
    /// escapes, the folded lines and the indentation of the scalar. It is exact, so it is used instead of the
    /// estimate of [`Origin::map`] whenever it knows the offset.
    pub locate: Option<Locate<'a>>,
}

impl fmt::Debug for Origin<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Origin")
            .field("line", &self.line)
            .field("col", &self.col)
            .field("literal", &self.literal)
            .field("indent", &self.indent)
            .field("quoted", &self.quoted)
            .field("locate", &self.locate.is_some())
            .finish()
    }
}

/// A position in the YAML file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub col: usize,
    /// Whether the position is guaranteed to be the position of the text in the file: literal blocks with a known
    /// indentation, or whatever [`Origin::locate`] gave. Otherwise it is a best effort which can be off.
    pub exact: bool,
}

impl Origin<'_> {
    /// Map maps a line and column inside the script to a position in the YAML file.
    pub fn map(&self, line: usize, col: usize) -> Position {
        if self.literal && self.indent > 0 {
            return Position { line: self.line + line, col: self.indent + col, exact: true };
        }
        if self.literal {
            // unknown indentation: the line is right, the column is not
            return Position { line: self.line + line, col, exact: false };
        }
        let mut p = Position { line: self.line + line - 1, col, exact: false };
        if line == 1 {
            p.col = self.col + col - 1;
            if self.quoted {
                p.col += 1;
            }
        }
        p
    }
}

/// `%q` of a slice of strings in Go: `["a" "b"]`.
pub fn go_quotes<S: AsRef<str>>(ss: &[S]) -> String {
    let v: Vec<String> = ss.iter().map(|s| jactionlint_core::gofmt::go_quote(s.as_ref())).collect();
    format!("[{}]", v.join(" "))
}
