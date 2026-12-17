//! The port of glob.go: the validation of the filter patterns of branches, tags and paths, with the errors and
//! columns of v2.
//!
//! v2 reads the pattern with Go's `text/scanner`, whose `Pos` decides the column of each error: the scanner reads one
//! character ahead, and the column of an error is the one of the last character taken with `Next`. [`Scanner`]
//! emulates the parts of it that matter.

use jactionlint_core::gofmt::{go_is_print, go_quote, go_quote_rune};

/// `scanner.EOF`.
const EOF: i32 = -1;

/// `InvalidGlobPattern`: an error of a glob pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidGlobPattern {
    /// A human readable error message.
    pub message: String,
    /// The 1-based column of the error in the pattern. 0 means that the error occurred before the first character
    /// (an empty pattern), or on a line after the first one, where v2 falls back to 0.
    pub column: usize,
}

impl std::fmt::Display for InvalidGlobPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.column, self.message)
    }
}

/// `%q` of a rune, where EOF (-1) is an invalid rune, which Go prints as U+FFFD.
fn quote_rune(c: i32) -> String {
    go_quote_rune(to_char(c))
}

fn to_char(c: i32) -> char {
    u32::try_from(c).ok().and_then(char::from_u32).unwrap_or('\u{fffd}')
}

/// The state of Go's `text/scanner.Scanner` which `Next`, `Peek` and `Pos` use.
struct Scanner {
    chars: Vec<char>,
    i: usize,
    line: usize,
    column: usize,
    last_line_len: usize,
    last_char_len: usize,
    /// The character read ahead; -2 before the first read.
    ch: i32,
}

impl Scanner {
    fn new(pat: &str) -> Scanner {
        Scanner { chars: pat.chars().collect(), i: 0, line: 1, column: 0, last_line_len: 0, last_char_len: 0, ch: -2 }
    }

    /// `next` of the scanner: reads one character. A NUL character is an error of the scanner, returned in `err`.
    fn read(&mut self, err: &mut Vec<String>) -> i32 {
        if self.i >= self.chars.len() {
            if self.last_char_len > 0 {
                self.column += 1;
            }
            self.last_char_len = 0;
            return EOF;
        }
        let c = self.chars[self.i];
        self.i += 1;
        self.last_char_len = c.len_utf8();
        self.column += 1;
        if c == '\0' {
            err.push("invalid character NUL".to_string());
        }
        if c == '\n' {
            self.line += 1;
            self.last_line_len = self.column;
            self.column = 0;
        }
        c as i32
    }

    /// `Pos`: the line and the column of the character after the last one taken with `Next`.
    fn pos(&self) -> (usize, usize) {
        if self.column > 0 {
            (self.line, self.column)
        } else if self.last_line_len > 0 {
            (self.line - 1, self.last_line_len)
        } else {
            (1, 1)
        }
    }
}

/// `globValidator`.
struct GlobValidator {
    is_ref: bool,
    prec: bool,
    errs: Vec<InvalidGlobPattern>,
    scan: Scanner,
    pat: String,
    /// Whether an error of the scanner was reported. Only the first one is: each message quotes the whole pattern, so
    /// one per NUL character would grow with the square of the number of NULs.
    scan_error_reported: bool,
}

impl GlobValidator {
    fn error(&mut self, msg: String) {
        let (line, col) = self.scan.pos();
        // - 1 because the character at the error position is already eaten from the scanner
        let c = if line > 1 { 0 } else { col - 1 };
        self.errs.push(InvalidGlobPattern { message: msg, column: c });
    }

    /// Reports the first error of the scanner itself, as the `Error` function of the scanner does in v2.
    fn scan_errors(&mut self, errs: Vec<String>) {
        for m in errs {
            if self.scan_error_reported {
                return;
            }
            self.scan_error_reported = true;
            let msg = format!("error while scanning glob pattern {}: {m}", go_quote(&self.pat));
            self.error(msg);
        }
    }

    fn peek(&mut self) -> i32 {
        if self.scan.ch == -2 {
            let mut errs = Vec::new();
            self.scan.ch = self.scan.read(&mut errs);
            if self.scan.ch == 0xfeff {
                self.scan.ch = self.scan.read(&mut errs); // ignore BOM
            }
            self.scan_errors(errs);
        }
        self.scan.ch
    }

    fn next(&mut self) -> i32 {
        let ch = self.peek();
        if ch != EOF {
            let mut errs = Vec::new();
            self.scan.ch = self.scan.read(&mut errs);
            self.scan_errors(errs);
        }
        ch
    }

    fn unexpected(&mut self, c: i32, what: &str, why: &str) {
        let unexpected =
            if c == EOF { "unexpected EOF".to_string() } else { format!("unexpected character {}", quote_rune(c)) };
        let while_ = if what.is_empty() { String::new() } else { format!(" while checking {what}") };
        self.error(format!("invalid glob pattern. {unexpected}{while_}. {why}"));
    }

    fn invalid_ref_char(&mut self, c: i32, why: &str) {
        let ch = to_char(c);
        let shown = if c >= 0 && go_is_print(ch) { format!("'{ch}'") } else { quote_rune(c) };
        self.error(format!(
            "character {shown} is invalid for branch and tag names. {why}. see `man git-check-ref-format` for more details. note that regular expression is unavailable"
        ));
    }

    fn validate_next(&mut self) -> bool {
        let mut c = self.next();
        let mut prec = true;

        match u32::try_from(c).ok().and_then(char::from_u32) {
            Some('\\') => match u32::try_from(self.peek()).ok().and_then(char::from_u32) {
                Some('[' | '?' | '*') => {
                    c = self.next(); // eat escaped character
                    if self.is_ref {
                        let p = self.peek();
                        self.invalid_ref_char(p, "ref name cannot contain spaces, ~, ^, :, [, ?, *");
                    }
                }
                Some('+' | '\\' | '!') => {
                    c = self.next(); // eat escaped character
                }
                _ => {
                    // file path can contain '\' (`mkdir 'foo\bar'` works)
                    if self.is_ref {
                        self.invalid_ref_char(
                            '\\' as i32,
                            "only special characters [, ?, +, *, \\, ! can be escaped with \\",
                        );
                        c = self.next();
                    }
                }
            },
            Some('?') => {
                if !self.prec {
                    self.unexpected(
                        '?' as i32,
                        "special character ? (zero or one)",
                        "the preceding character must not be special character",
                    );
                }
                prec = false;
            }
            Some('+') => {
                if !self.prec {
                    self.unexpected(
                        '+' as i32,
                        "special character + (one or more)",
                        "the preceding character must not be special character",
                    );
                }
                prec = false;
            }
            Some('*') => prec = false,
            Some('[') => 'bracket: {
                if self.peek() == ']' as i32 {
                    c = self.next(); // eat ]
                    self.unexpected(']' as i32, "content of character match []", "character match must not be empty");
                    break 'bracket;
                }

                let mut chars = 0;
                loop {
                    c = self.next();
                    if c == ']' as i32 {
                        break;
                    }
                    if c == EOF {
                        self.unexpected(c, "end of character match []", "missing ]");
                        return false;
                    }
                    if self.peek() != '-' as i32 {
                        // in case of single character
                        chars += 1;
                        continue;
                    }
                    // When match is range of character like 0-9

                    chars += 2; // actually one or more. but this is ok since we only check chars > 1 later
                    let s = c;
                    self.next(); // eat - (v2 keeps it in c, which the next character replaces)
                    let p = self.peek();
                    if p == ']' as i32 {
                        c = self.next(); // eat ]
                        self.unexpected(c, "character range in []", "end of range is missing");
                        break;
                    } else if p != EOF {
                        c = self.next(); // eat end of range
                        if s > c {
                            let why = format!(
                                "start of range {} ({s}) is larger than end of range {} ({c})",
                                quote_rune(s),
                                quote_rune(c)
                            );
                            self.unexpected(c, "character range in []", &why);
                        }
                    }
                }

                if chars == 1 {
                    self.unexpected(
                        c,
                        "character match []",
                        "character match with single character is useless. simply use x instead of [x]",
                    );
                }
            }
            Some('\r') => {
                if self.peek() == '\n' as i32 {
                    c = self.next();
                }
                self.unexpected(c, "", "newline cannot be contained");
            }
            Some('\n') => self.unexpected('\n' as i32, "", "newline cannot be contained"),
            Some(' ' | '\t' | '~' | '^' | ':') if self.is_ref => {
                self.invalid_ref_char(c, "ref name cannot contain spaces, ~, ^, :, [, ?, *");
            }
            _ => {}
        }
        self.prec = prec;

        if self.peek() == EOF {
            if self.is_ref && (c == '/' as i32 || c == '.' as i32) {
                self.invalid_ref_char(c, "ref name must not end with / and .");
            }
            return false;
        }

        true
    }

    fn validate(&mut self) {
        if self.pat.is_empty() {
            self.error("glob pattern cannot be empty".to_string());
            return;
        }

        // Handle first character if necessary
        let first = self.peek();
        if first == '/' as i32 {
            if self.is_ref {
                self.next();
                self.invalid_ref_char('/' as i32, "ref name must not start with /");
                self.prec = true;
            }
        } else if first == '!' as i32 {
            self.next();
            if self.peek() == EOF {
                self.unexpected(
                    '!' as i32,
                    "! at first character (negate pattern)",
                    "at least one character must follow !",
                );
                return;
            }
            self.prec = false;
        }

        while self.validate_next() {}
    }
}

/// `validateGlob`.
fn validate_glob(pat: &str, is_ref: bool) -> Vec<InvalidGlobPattern> {
    let mut v = GlobValidator {
        is_ref,
        prec: false,
        errs: Vec::new(),
        scan: Scanner::new(pat),
        pat: pat.to_string(),
        scan_error_reported: false,
    };
    v.validate();
    v.errs
}

/// `ValidateRefGlob`: the errors of a glob pattern for Git ref names.
/// <https://docs.github.com/en/actions/using-workflows/workflow-syntax-for-github-actions#filter-pattern-cheat-sheet>
pub fn validate_ref_glob(pat: &str) -> Vec<InvalidGlobPattern> {
    validate_glob(pat, true)
}

/// `ValidatePathGlob`: the errors of a glob pattern for file paths.
pub fn validate_path_glob(pat: &str) -> Vec<InvalidGlobPattern> {
    let p = pat.trim_matches(jactionlint_workflow::ast::go_space);

    let mut errs = Vec::new();
    if pat != p {
        errs.push(InvalidGlobPattern {
            message: "leading and trailing spaces are not allowed in glob path".to_string(),
            column: 0,
        });
    }

    // '.' is not handled by path filter (#521)
    let p = p.strip_prefix('!').unwrap_or(p);
    if p == "." || p == ".." || p.starts_with("./") || p.starts_with("../") {
        errs.push(InvalidGlobPattern { message: "'.' and '..' are not allowed in glob path".to_string(), column: 0 });
    }

    if !errs.is_empty() {
        return errs;
    }

    validate_glob(pat, false)
}

#[cfg(test)]
mod tests;
