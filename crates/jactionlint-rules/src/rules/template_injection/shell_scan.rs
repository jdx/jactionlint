//! Where a `${{ }}` placeholder sits in a POSIX shell script and how it is quoted (shell_scan.go), which the fixes of
//! template-injection read ([`super::fix`]).

use jactionlint_shell::runscript;

/// `shQuote`: how a position of a POSIX shell script is quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShQuote {
    #[default]
    Unquoted,
    Double,
    Single,
}

/// `shPlace`: where a `${{ }}` placeholder sits in a shell script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShPlace {
    /// The quoting of the shell at the placeholder.
    pub quote: ShQuote,
    /// The placeholder is somewhere a shell scanner this small cannot reason about (command substitution,
    /// here-documents, comments, ...). No replacement is attempted for it.
    pub cannot: bool,
    /// Why replacing the placeholder with a variable expansion could change what the script does for benign values,
    /// e.g. the value is not quoted so quoting it changes word splitting. Empty when the replacement is equivalent.
    pub unsafe_: &'static str,
    /// Why no replacement is made for an unquoted placeholder: it is in a position of the script which is not
    /// provably a single word, so quoting it would change word splitting and globbing. `cannot` is true then. Empty
    /// for the placeholders which are quoted or are the value of an assignment.
    pub split: &'static str,
}

/// `splitReason`: why an unquoted placeholder is not quoted by a fix.
pub const SPLIT_REASON: &str = "the expression is an unquoted argument of the script, so quoting it would change word splitting and globbing when the value is meant to expand to several words. quote it by hand, or pass it through an environment variable and expand it the way the script needs";

/// `shSpan`: the byte range `[start, end)` of a placeholder in a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShSpan {
    pub start: usize,
    pub end: usize,
}

/// `analyzeShellPlaceholders`: scans a POSIX shell script (bash or sh) and tells for each placeholder how it is
/// quoted. The scanner knows single and double quotes, backslashes, comments and the constructs which it cannot
/// follow. It does not parse the shell language. Anything it does not understand makes the placeholders "cannot" so
/// that no edit is made.
pub fn analyze_shell_placeholders(script: &str, spans: &[ShSpan]) -> Vec<ShPlace> {
    let s = script.as_bytes();
    let mut places = vec![ShPlace::default(); spans.len()];
    let mut next = 0; // index of the next placeholder to meet
    let mut quote = ShQuote::Unquoted;
    let mut in_comment = false;
    let mut in_dbrack = false; // between [[ and ]]
    let mut word: Vec<u8> = Vec::new();
    let mut word_plain = true; // the current word has no quote or placeholder
    let mut global_bad = false;
    // the words of the current simple command, a placeholder or a quoted part makes the word "\x00"
    let mut cmd: Vec<String> = Vec::new();
    // the depth of the array assignments, name=( ... ), the scanner is in
    let mut arrays = 0usize;

    let end_word = |word: &mut Vec<u8>,
                    word_plain: &mut bool,
                    cmd: &mut Vec<String>,
                    in_dbrack: &mut bool,
                    global_bad: &mut bool| {
        if !word.is_empty() || !*word_plain {
            if *word_plain {
                cmd.push(String::from_utf8_lossy(word).into_owned());
            } else {
                cmd.push("\x00".to_string());
            }
        }
        if *word_plain && !word.is_empty() {
            match word.as_slice() {
                b"[[" => *in_dbrack = true,
                b"]]" => *in_dbrack = false,
                b"case" | b"select" | b"coproc" => *global_bad = true,
                _ => {}
            }
        }
        word.clear();
        *word_plain = true;
    };
    macro_rules! end_word {
        () => {
            end_word(&mut word, &mut word_plain, &mut cmd, &mut in_dbrack, &mut global_bad)
        };
    }
    let starts_at = |next: usize, i: usize| next < spans.len() && spans[next].start == i;

    let mut i = 0;
    while i < s.len() {
        if starts_at(next, i) {
            let p = &mut places[next];
            p.quote = quote;
            if in_comment || (i > 0 && s[i - 1] == b'\\' && quote != ShQuote::Single) {
                p.cannot = true;
            } else if quote == ShQuote::Unquoted && (arrays > 0 || in_word_list(&cmd)) {
                // The words of a list: the shell splits the value into the items. Quoting it makes one item of
                // them, which is another program, and leaving it be is what the script asked for, so there is
                // nothing to change but the script
                p.cannot = true;
                p.split = SPLIT_REASON;
            } else if quote == ShQuote::Unquoted {
                // an unquoted argument: quoting it changes word splitting and globbing as well
                p.cannot = true;
                p.split = SPLIT_REASON;
            }
            if in_dbrack && quote != ShQuote::Single && p.unsafe_.is_empty() {
                p.unsafe_ = "the value is in [[ ]] where quoting changes the meaning of patterns";
            }
            word_plain = false;
            i = spans[next].end;
            next += 1;
            continue;
        }
        let c = s[i];
        if in_comment {
            if c == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        match quote {
            ShQuote::Single => {
                if c == b'\'' {
                    quote = ShQuote::Unquoted;
                }
                i += 1;
                continue;
            }
            ShQuote::Double => {
                match c {
                    b'"' => quote = ShQuote::Unquoted,
                    // A backslash escapes the next character. A placeholder after it is detected through s[i-1]
                    // when the loop gets there.
                    b'\\' if !starts_at(next, i + 1) => i += 1,
                    b'`' => global_bad = true,
                    b'$' if i + 1 < s.len() && s[i + 1] == b'(' => global_bad = true,
                    _ => {}
                }
                i += 1;
                continue;
            }
            ShQuote::Unquoted => {}
        }

        match c {
            b' ' | b'\t' | b'\r' => end_word!(),
            b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'{' | b'}' => {
                end_word!();
                cmd.clear();
                if c == b'(' && i > 0 && s[i - 1] == b'=' {
                    arrays += 1;
                } else if c == b')' && arrays > 0 {
                    arrays -= 1;
                }
                if c == b'(' && i > 0 && matches!(s[i - 1], b'<' | b'>' | b'$') {
                    global_bad = true; // process substitution and command substitution
                }
            }
            b'<' => {
                if i + 1 < s.len() && s[i + 1] == b'<' {
                    global_bad = true; // here-document and here-string
                }
                end_word!();
            }
            b'>' => end_word!(),
            b'#' => {
                if word.is_empty() && word_plain {
                    in_comment = true;
                } else {
                    word.push(c);
                }
            }
            b'\\' => {
                word_plain = false;
                if !starts_at(next, i + 1) {
                    i += 1; // the escaped character is literal
                }
            }
            b'\'' => {
                word_plain = false;
                quote = ShQuote::Single;
            }
            b'"' => {
                word_plain = false;
                quote = ShQuote::Double;
            }
            b'`' => global_bad = true,
            b'$' => {
                if i + 1 < s.len() && matches!(s[i + 1], b'(' | b'\'' | b'"') {
                    global_bad = true;
                }
                word.push(c);
            }
            _ => word.push(c),
        }
        i += 1;
    }
    end_word!();
    for p in places.iter_mut().skip(next) {
        p.cannot = true; // the scanner skipped it, so it does not know where it is
    }
    if quote != ShQuote::Unquoted {
        global_bad = true; // unterminated quote
    }
    if global_bad {
        for p in places.iter_mut() {
            p.cannot = true;
            p.split = ""; // the script is not understood, so the position is not known either
        }
        return places;
    }
    // The scanner above does not know the shell grammar. The parser does: an unquoted placeholder in the words of a
    // for/select list or of an array assignment is meant to be split, wherever it sits (after braces, prefix
    // assignments, ${var} words, ...). A script which does not parse is not touched.
    let parsed = runscript::analyze(script, "bash");
    for (i, p) in places.iter_mut().enumerate() {
        if p.quote != ShQuote::Unquoted || (p.cannot && p.split.is_empty()) {
            continue;
        }
        // A script which does not parse is not touched: the scanner's verdict stays
        let Ok(parsed) = &parsed else { continue };
        if parsed.in_split_list(spans[i].start) {
            p.cannot = true;
            p.split = SPLIT_REASON;
        } else if parsed.in_assign_value(spans[i].start) {
            // The value of an assignment is not split, so the position is a single word. The parser knows what is
            // an assignment (prefix assignments, redirection targets, ${var} and the like are not mistaken for one)
            p.cannot = false;
            p.split = "";
            if p.unsafe_.is_empty() {
                p.unsafe_ = "the value is not quoted so quoting it changes the text of the script";
            }
        }
    }
    places
}

/// `inWordList`: the words of the command so far are the start of the list of "for NAME in" or "select NAME in",
/// where the unquoted words after "in" are split and expanded into the items.
pub fn in_word_list(cmd: &[String]) -> bool {
    let mut cmd = cmd;
    while let Some(first) = cmd.first() {
        if matches!(first.as_str(), "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "time") {
            cmd = &cmd[1..];
            continue;
        }
        break;
    }
    cmd.len() >= 3 && (cmd[0] == "for" || cmd[0] == "select") && cmd[2] == "in"
}
