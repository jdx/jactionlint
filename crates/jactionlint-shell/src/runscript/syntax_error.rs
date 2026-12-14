//! syntax_error.go: the syntax errors of a script which bash reports as well.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::syntax::{self, Error};

/// A syntax error of a script, as far as it is one for bash itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxProblem {
    /// The byte offset in the script where the parser stopped (the opening token for an unclosed one).
    pub offset: usize,
    /// The message of the parser, such as "`if` statement must end with `fi`".
    pub text: String,
}

/// SyntaxError parses the script as bash and returns the syntax error that the shell reports as well, or None. The
/// script must not contain `${{ }}` expressions any more (see the caller), and the offset of the problem is a byte
/// offset in it. The point is not to find every syntax error. It is to report none that bash accepts, so it returns
/// None whenever the parser and bash may disagree:
///
/// - the parser fails with something other than a syntax error (a construct that exists only in another shell, a
///   failure inside the parser),
/// - the message is not one of the structural errors that bash finds while it reads the script: an unclosed quote, a
///   missing "fi", "done" or "esac", a keyword where it does not belong, a command without its operand. Bash checks
///   the other kinds only when it runs the command (a bad substitution such as "${x<}", the syntax of an arithmetic
///   expression, the name of an array), and a here-document that is not closed is a warning for it,
/// - the problem is after the first here-document, backquote or "((" of the script (see `lazily_parsed_from`). Bash
///   does not read the body of a here-document, it parses a command in backquotes only when it runs it, and it
///   evaluates an arithmetic expression only then, so a problem the parser finds in there is not a syntax error of
///   the script. (A here-document that is closed is skipped, too: the parser reads its expansions, the shell does
///   not.)
pub fn syntax_error(script: &str) -> Option<SyntaxProblem> {
    let parsed = catch_unwind(AssertUnwindSafe(|| syntax::parse(script))).ok()?;
    let Err(Error::Parse(pe)) = parsed else {
        return None;
    };
    if !pe.pos.is_valid() || !structural_syntax_error(&pe.text) {
        return None;
    }
    let off = pe.pos.offset();
    if off > script.len() {
        return None;
    }
    if let Some(limit) = lazily_parsed_from(script)
        && off >= limit
    {
        return None;
    }
    if bad_expansion(script) {
        return None;
    }
    Some(SyntaxProblem { offset: off, text: pe.text })
}

/// structuralSyntaxErrors are the messages of the parser for the mistakes which bash reports when it reads the
/// script, as parts of the message. The other messages are not reported: see [`syntax_error`].
const STRUCTURAL_SYNTAX_ERRORS: &[&str] = &[
    "reached EOF without closing quote",
    "without matching `", // reached EOF without matching `$(` with `)`, reached `)` without matching `[[` with `]]`
    "statement must end with",
    "can only be used to end",
    "can only be used to close",
    "can only be used in an `if`", // `then`, `elif` and `else`
    "can only be used in a loop",
    "can only be used in a case clause",
    "must be followed by a statement",
    "must be followed by `then`",
    "must be followed by `do`",
    "can only immediately follow a statement",
    "can only contain words and redirects",
];

fn structural_syntax_error(text: &str) -> bool {
    // "reached X without matching Y" is reported only when X is the end of the script. A closer found earlier
    // ("${a:(-4}", "${a[0}") is a bad substitution for bash, which fails when it runs the command and finds where the
    // expansion ends differently from the parser.
    if text.contains("without matching `") && !text.starts_with("reached EOF without matching `") {
        return false;
    }
    // A redirection without its file ("echo a >"). The operators of a [[ ]] test ("[[ a =~ ]]") are not read the way
    // bash does: it accepts "=~&&" where the parser wants a word
    if text.contains("must be followed by a word") {
        return text.starts_with("`>") || text.starts_with("`<") || text.starts_with("`&>");
    }
    STRUCTURAL_SYNTAX_ERRORS.iter().any(|s| text.contains(s))
}

/// lazilyParsedFrom returns the offset of the first here-document operator ("<<", not "<<<"), backquote or "(("
/// (an arithmetic expansion or command) of the script, or None when it has none. Bash reads none of them as the
/// parser does: the body of a here-document is text for it, a command in backquotes is parsed when it runs, and an
/// arithmetic expression is evaluated when it runs. An operator in a string or a comment counts as well, which only
/// makes the check stricter.
fn lazily_parsed_from(script: &str) -> Option<usize> {
    let mut limit = script.find('`');
    if let Some(i) = script.find("((")
        && limit.is_none_or(|l| i < l)
    {
        limit = Some(i);
    }
    let b = script.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] != b'<' || b[i + 1] != b'<' {
            i += 1;
            continue;
        }
        if i + 2 < b.len() && b[i + 2] == b'<' {
            i += 3; // <<<
            continue;
        }
        if limit.is_none_or(|l| i < l) {
            limit = Some(i);
        }
        break;
    }
    limit
}

/// badExpansion reports whether the script has "${" that is not followed by the start of a parameter name or one of
/// the operators that come right after the brace ("${|x}" and "${;x}" are bad substitutions for bash, which finds
/// where the expansion ends differently from the parser). The check is for the whole script because the parser's
/// error is not where the expansion is.
fn bad_expansion(script: &str) -> bool {
    let b = script.as_bytes();
    let mut i = 0;
    loop {
        let Some(j) = script[i..].find("${") else {
            return false;
        };
        i += j + 2;
        if i >= b.len() {
            return true;
        }
        let c = b[i];
        if !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'#' | b'!' | b'@' | b'*' | b'?' | b'$' | b'-')) {
            return true;
        }
    }
}
