//! What github-env needs to tell a value that was made safe before it is written to $GITHUB_ENV or $GITHUB_PATH
//! (rule_github_env_sanitize.go). Two things make an outsider's value harmless there:
//!
//!   - it cannot carry a newline, so it cannot add a variable: `tr -d '\n'`, `${v//$'\n'/}`, `head -n 1`;
//!   - it was cut down to a character set, or validated against one, that holds no newline, slash or dot:
//!     `sed 's/[^a-zA-Z0-9-]/-/g'`, `${v//[^a-zA-Z0-9]/}`, `[[ "$v" =~ ^[a-z0-9]+$ ]] || exit 1`.
//!
//! A directory added to $GITHUB_PATH is dangerous without a newline, so only the second kind makes it safe.

use std::collections::{HashMap, HashSet};

use jactionlint_shell::runscript::{Command, Script, Word};

use super::{GoRe, go_regex};

/// `destShell`: the destination of the command-injection rule: the value is parsed as shell code. Only a value cut
/// down to harmless characters is safe there, a value without newlines is not (`;` and `$(...)` still run), and the
/// characters of a path do not matter (`.`, `/` and `:` are harmless in a command).
pub const DEST_SHELL: &str = "SHELL";

/// `destOutput` (rule_output_clobbering.go): the destination of the data flow of output-clobbering: a record of the
/// file $GITHUB_OUTPUT.
pub const DEST_OUTPUT: &str = "GITHUB_OUTPUT";

/// `destOutputLine`: the destination of a line of $GITHUB_OUTPUT that an outsider writes as a whole: there is no
/// constant `name=` in front of the text, so one line is already a record (`approved=true`), and only a text cut down
/// to letters, digits, `_` and `-` is safe.
pub const DEST_OUTPUT_LINE: &str = "OUTPUT_LINE";

/// `strictDest`: only a value cut down to a strict set of characters is safe for the destination.
pub fn strict_dest(dest: &str) -> bool {
    dest == "GITHUB_PATH" || dest == DEST_OUTPUT_LINE
}

/// `sanitizeKind`: what a command or an expansion guarantees about its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SanitizeKind {
    None,
    /// The output has no newline.
    Newline,
    /// The output holds only letters, digits and a few harmless characters.
    Charset,
}

impl SanitizeKind {
    /// `satisfies`: the guarantee is enough for a write to the destination ("GITHUB_ENV" or "GITHUB_PATH") or for
    /// the code of a shell ([`DEST_SHELL`]).
    pub fn satisfies(self, dest: &str) -> bool {
        if strict_dest(dest) || dest == DEST_SHELL {
            return self == SanitizeKind::Charset;
        }
        self != SanitizeKind::None
    }
}

static RE_SET_CLASS: GoRe = GoRe::new(|| go_regex(r"\[:(alnum|alpha|digit|lower|upper|xdigit):\]"));

/// `charsetSafe`: a literal holds only letters, digits and a few punctuation marks that are harmless in a value. For
/// a path the dot, slash and colon are not.
pub fn charset_safe(set: &str, for_path: bool) -> bool {
    set.chars().all(|r| safe_char(r, for_path))
}

fn safe_char(r: char, for_path: bool) -> bool {
    r.is_ascii_alphanumeric() || r == '_' || r == '-' || (!for_path && "./:+@,=".contains(r))
}

/// `setSafe`: a set of characters (the inside of a bracket expression or the argument of tr) allows only characters
/// that [`charset_safe`] accepts. A range allows every character between its ends, so `0-z` or `+-=` is unsafe even
/// though it is spelled with safe characters: it lets `;`, `<` or `` ` `` through. A `-` at either end of the set
/// (or next to a class such as `[:alnum:]`) is itself. Unlike v2, which checked only how the set is spelled.
pub fn set_safe(set: &str, for_path: bool) -> bool {
    RE_SET_CLASS.split(set).all(|part| {
        let cs: Vec<char> = part.chars().collect();
        let mut i = 0;
        while i < cs.len() {
            if i + 2 < cs.len() && cs[i + 1] == '-' {
                let (lo, hi) = (cs[i], cs[i + 2]);
                if lo > hi || !(lo..=hi).all(|r| safe_char(r, for_path)) {
                    return false;
                }
                i += 3;
            } else {
                if !safe_char(cs[i], for_path) {
                    return false;
                }
                i += 1;
            }
        }
        true
    })
}

/// `setHasNewline`: a tr set or a sed/bash pattern names the newline.
pub fn set_has_newline(set: &str) -> bool {
    set.contains(r"\n") || set.contains(r"\012") || set.contains("[:space:]") || set.contains("[:cntrl:]")
}

/// `cannotAddRecords` (rule_output_clobbering.go): what the command prints is a number, a hash or base64 on one line,
/// whatever it reads: no value of the input can add a record.
pub fn cannot_add_records(c: &Command) -> bool {
    match c.name.as_str() {
        "base64" => !c.has_flag(&["-d", "-D", "--decode"]),
        "wc" | "md5sum" | "sha1sum" | "sha224sum" | "sha256sum" | "sha384sum" | "sha512sum" | "b2sum" | "cksum"
        | "shasum" => true,
        "grep" | "egrep" | "fgrep" => c.has_flag(&["-c", "--count"]),
        _ => false,
    }
}

/// `commandSanitizes`: what the output of the command guarantees whatever its input is.
pub fn command_sanitizes(c: &Command, dest: &str) -> SanitizeKind {
    if dest == DEST_OUTPUT && cannot_add_records(c) {
        return SanitizeKind::Newline;
    }
    if dest == DEST_OUTPUT_LINE && cannot_add_records(c) {
        return SanitizeKind::Charset;
    }
    match c.name.as_str() {
        "tr" => {
            let (del, comp) = (c.has_flag(&["-d"]), c.has_flag(&["-c", "-C"]));
            if c.positional.is_empty() || c.positional[0].dynamic() {
                return SanitizeKind::None;
            }
            let set1 = &c.positional[0].value;
            if del && comp {
                if !set_has_newline(set1) && set_safe(set1, strict_dest(dest)) {
                    return SanitizeKind::Charset;
                }
            } else if del {
                if set_has_newline(set1) {
                    return SanitizeKind::Newline;
                }
            } else if c.positional.len() == 2 && !c.positional[1].dynamic() {
                let set2 = &c.positional[1].value;
                // the characters outside set1 become those of set2, so they must be as harmless as the kept ones
                if comp
                    && !set_has_newline(set1)
                    && set_safe(set1, strict_dest(dest))
                    && !set_has_newline(set2)
                    && set_safe(set2, strict_dest(dest))
                {
                    return SanitizeKind::Charset;
                }
                if !comp && set_has_newline(set1) && !set_has_newline(set2) {
                    return SanitizeKind::Newline;
                }
            }
        }
        "head" => {
            if first_line_only(c) {
                return SanitizeKind::Newline;
            }
        }
        "printf" => {
            if dest == DEST_SHELL && printf_quotes(c) {
                return SanitizeKind::Charset;
            }
        }
        "wc" | "md5sum" | "sha1sum" | "sha224sum" | "sha256sum" | "sha384sum" | "sha512sum" | "b2sum" | "cksum"
        | "shasum" | "sum" => {
            // what they print is a number or a hexadecimal digest, whatever they read
            if dest == DEST_SHELL {
                return SanitizeKind::Charset;
            }
        }
        "base64" => {
            if dest == DEST_SHELL && !c.has_flag(&["-d", "-D", "--decode"]) {
                return SanitizeKind::Charset;
            }
        }
        "sed" => {
            let mut scripts = c.flag_values(&["-e", "--expression"]);
            if scripts.is_empty() && !c.positional.is_empty() {
                scripts.push(c.positional[0].clone());
            }
            let mut best = SanitizeKind::None;
            for w in &scripts {
                if !static_word(w) {
                    continue;
                }
                let k = sed_sanitizes(&w.value, c.has_flag(&["-z"]), dest);
                if k > best {
                    best = k;
                }
            }
            return best;
        }
        _ => {}
    }
    SanitizeKind::None
}

/// `staticWord`: the word has no expression, variable or substitution; a single quoted word with a `$` in it (a sed
/// script) is static.
pub fn static_word(w: &Word) -> bool {
    w.exprs.is_empty() && w.vars.is_empty() && !w.subst
}

/// `firstLineOnly`: `head` prints one line: `head -1`, `head -n 1`, `head -n1`.
fn first_line_only(c: &Command) -> bool {
    for f in &c.flags {
        if f.name == "-1" || f.name == "-n1" {
            return true;
        }
        if (f.name == "-n" || f.name == "--lines") && f.value.as_ref().is_some_and(|v| !v.dynamic() && v.value == "1") {
            return true;
        }
    }
    c.has_flag(&["-n"]) && c.positional.first().is_some_and(|p| p.value == "1")
}

static RE_SED_WHITELIST: GoRe = GoRe::new(|| go_regex(r"s/\[\^([^\]]+)\]/([^/\n]*)/[0-9I]*g"));
static RE_SED_NEWLINE: GoRe = GoRe::new(|| go_regex(r"s/(\\n|\\r\\n|\\s|\[\[:space:\]\])/"));

/// `sedSanitizes`: judges the script of sed. sed works on one line at a time, so a whitelist replaces every
/// character of a line but never its newline (unless -z puts the whole input in one line): a set that holds `=`
/// still lets a value carry a second line `NAME=value`. The replacement is held to the same set as the kept
/// characters: `s/[^a-z]/;/g` keeps every `;` of the value, and `s/[^a-z]/./g` writes dots to a path.
fn sed_sanitizes(script: &str, nul_separated: bool, dest: &str) -> SanitizeKind {
    if let Some(m) = RE_SED_WHITELIST.captures(script)
        && set_safe(&m[1], strict_dest(dest))
        && charset_safe(&m[2], strict_dest(dest))
        && !set_has_newline(&m[2])
        && !m[2].contains('&')
        && (nul_separated || !m[1].contains('=') && !m[2].contains('='))
    {
        return SanitizeKind::Charset;
    }
    if RE_SED_NEWLINE.is_match(script) && (nul_separated || script.contains('N')) {
        return SanitizeKind::Newline;
    }
    SanitizeKind::None
}

/// `keepsSanitized`: the stage of a pipeline, which comes after the sanitizing one, cannot bring back what the
/// sanitizer took out. Only stages that select, cut or reorder the lines they get qualify, and the translations that
/// are proven not to write a newline (or, for a path, anything but a deletion). sed, tr, awk, printf, xargs and the
/// like can write a newline or a dot whatever they read, so unless one of them is proven harmless below the pipeline
/// is not trusted.
pub fn keeps_sanitized(c: &Command, dest: &str) -> bool {
    match c.name.as_str() {
        "head" | "tail" | "sort" | "uniq" | "wc" | "rev" | "tee" => true,
        "cut" => !c.has_flag(&["--output-delimiter"]),
        "tr" => tr_keeps(c, dest),
        "sed" => !strict_dest(dest) && sed_keeps(c),
        _ => false,
    }
}

static RE_TR_PLAIN: GoRe = GoRe::new(|| go_regex(r"^[A-Za-z0-9 _.,:;@/+=-]*$"));

/// `trKeeps`: `tr -d SET`, `tr -s SET` and, for the environment, `tr SET1 SET2` with plain sets: none of them can
/// write a newline that was not in the input.
fn tr_keeps(c: &Command, dest: &str) -> bool {
    if c.flags.iter().any(|f| !matches!(f.name.as_str(), "-d" | "-s" | "-c" | "-C" | "-ds" | "-sd")) {
        return false;
    }
    if c.positional.is_empty() || c.positional.len() > 2 {
        return false;
    }
    if c.positional.iter().any(|p| p.dynamic() || !RE_TR_PLAIN.is_match(&p.value)) {
        return false;
    }
    if c.positional.len() == 2 && (strict_dest(dest) || c.has_flag(&["-d"])) {
        return !strict_dest(dest) && !c.has_flag(&["-d"]);
    }
    true
}

static RE_SED_FLAGS: GoRe = GoRe::new(|| go_regex(r"^[gIi0-9]*$"));

/// `reSedEscape`: the escapes of sed that stand for a control character or a character by number: a newline (or a
/// tab, a return) in the replacement, or one `\x0a` away.
static RE_SED_ESCAPE: GoRe = GoRe::new(|| go_regex(r"\\[nrtfvaxocd0-9]"));

/// `sedPlainSubstitution`: the script is one `s/old/new/flags` (any of / | # , as the delimiter) whose parts write
/// no newline: no `\n`, `\r`, `\t` or numbered escape, and no newline.
fn sed_plain_substitution(script: &str) -> bool {
    let b = script.as_bytes();
    if b.len() < 4 || b[0] != b's' || !b"/|#,".contains(&b[1]) {
        return false;
    }
    let parts: Vec<&str> = script[2..].split(&script[1..2]).collect();
    if parts.len() != 3 || !RE_SED_FLAGS.is_match(parts[2]) {
        return false;
    }
    !script.contains('\n') && !RE_SED_ESCAPE.is_match(script)
}

/// `sedKeeps`: only `s/old/new/flags` scripts whose parts hold no backslash and no newline; a newline in the input
/// is not possible (it was removed), so & cannot bring one either.
fn sed_keeps(c: &Command) -> bool {
    if c.has_flag(&["-z", "-s", "-i", "-n", "--null-data", "--in-place"]) {
        return false;
    }
    let mut scripts = c.flag_values(&["-e", "--expression"]);
    if scripts.is_empty() && !c.positional.is_empty() {
        scripts.push(c.positional[0].clone());
    }
    !scripts.is_empty() && scripts.iter().all(|w| static_word(w) && sed_plain_substitution(&w.value))
}

/// `sanitizedCommands`: the commands of the substitutions of the word (indexes of the commands of the script) whose
/// output is made safe for the destination: a pipeline with a sanitizing stage followed by commands that keep it, or
/// a sanitizing command on its own. The earlier stages of the pipeline and the commands inside them are included, so
/// what they read does not matter.
pub fn sanitized_commands(s: &Script, w: &Word, dest: &str) -> HashSet<usize> {
    let mut out = HashSet::new();
    if w.subs.is_empty() {
        return out;
    }
    let mut spans = Vec::new();
    let mut seen = HashSet::new();
    for &ci in &w.subs {
        let c = &s.commands[ci];
        if let Some(p) = c.pipeline {
            if !seen.insert(p) {
                continue;
            }
            let p = &s.pipelines[p];
            let mut found = None;
            for (i, st) in p.stages.iter().enumerate() {
                for &sc in &st.commands {
                    if command_sanitizes(&s.commands[sc], dest).satisfies(dest) {
                        found = Some(i);
                    }
                }
            }
            let Some(found) = found else { continue };
            let ok = p.stages[found + 1..]
                .iter()
                .all(|st| st.commands.iter().all(|&sc| keeps_sanitized(&s.commands[sc], dest)));
            if ok {
                spans.push((p.loc.offset, p.loc.end));
            }
            continue;
        }
        if command_sanitizes(c, dest).satisfies(dest) {
            spans.push((c.loc.offset, c.loc.end));
        }
    }
    for &ci in &w.subs {
        let c = &s.commands[ci];
        if spans.iter().any(|&(from, to)| c.loc.offset >= from && c.loc.end <= to) {
            out.insert(ci);
        }
    }
    out
}

/// `rePrintfConversion`: a conversion of a printf format.
static RE_PRINTF_CONVERSION: GoRe = GoRe::new(|| go_regex(r"%[-+ #0-9.*]*[a-zA-Z%]"));

/// `printfQuotes`: the command is a `printf` that only prints its arguments quoted for the shell (`printf '%q'
/// "$x"`): the format has no conversion other than %q (and %%).
fn printf_quotes(c: &Command) -> bool {
    let Some(f) = c.positional.first() else { return false };
    if !static_word(f) {
        return false;
    }
    let mut found = false;
    for m in RE_PRINTF_CONVERSION.find_iter(&f.value) {
        match m.as_str().as_bytes()[m.len() - 1] {
            b'q' => found = true,
            b'%' => {}
            _ => return false,
        }
    }
    found
}

static RE_SANITIZED_EXPANSION: GoRe = GoRe::new(|| go_regex(r"\$\{([A-Za-z_][A-Za-z0-9_]*)//([^/]+)/([^}]*)\}"));
static RE_QUOTED_EXPANSION: GoRe = GoRe::new(|| go_regex(r"\$\{([A-Za-z_][A-Za-z0-9_]*)@Q\}"));

/// `sanitizedExpansions`: the names of the variables which the word expands with all occurrences of something
/// replaced, so no newline (or nothing but a harmless set) is left: `${v//[^a-zA-Z0-9]/}`, `${v//$'\n'/}`.
pub fn sanitized_expansions(raw: &str, dest: &str) -> Vec<String> {
    let mut names = Vec::new();
    for m in RE_SANITIZED_EXPANSION.captures_iter(raw) {
        let (pat, repl) = (&m[2], &m[3]);
        if set_has_newline(repl) || repl.contains('$') {
            continue;
        }
        let mut kind = SanitizeKind::None;
        if pat.starts_with("[^")
            && pat.ends_with(']')
            && set_safe(&pat[2..pat.len() - 1], strict_dest(dest))
            && charset_safe(repl, strict_dest(dest))
            && !set_has_newline(pat)
        {
            kind = SanitizeKind::Charset;
        } else if (pat.contains(r"$'\n'")
            || pat.contains(r"$'\r'")
            || pat.contains(r"$'\r\n'")
            || pat.contains("[[:space:]]")
            || pat.contains("[[:cntrl:]]"))
            && !pat.starts_with("[^")
        {
            kind = SanitizeKind::Newline;
        }
        if kind.satisfies(dest) {
            names.push(m[1].to_string());
        }
    }
    if dest == DEST_SHELL {
        // ${v@Q} quotes the value for reuse as shell input
        for m in RE_QUOTED_EXPANSION.captures_iter(raw) {
            names.push(m[1].to_string());
        }
    }
    names
}

/// `subtractOnce`: removes one occurrence of each of the items from the list.
pub fn subtract_once(list: Vec<String>, items: &[String]) -> Vec<String> {
    if items.is_empty() || list.is_empty() {
        return list;
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for it in items {
        *counts.entry(it).or_default() += 1;
    }
    let mut out = Vec::with_capacity(list.len());
    for s in list {
        if let Some(n) = counts.get_mut(s.as_str())
            && *n > 0
        {
            *n -= 1;
            continue;
        }
        out.push(s);
    }
    out
}

/// `reSafeRegexAtom`: what a validating regular expression may hold between its anchors: bracket expressions of
/// harmless characters, escaped punctuation, groups, alternation, quantifiers and literals.
static RE_SAFE_REGEX_ATOM: GoRe = GoRe::new(|| {
    go_regex(r"^(?:\[[^\]^]+\]|\\[.+*?()\[\]{}|\-/_]|\\[wd]|[A-Za-z0-9_\-]|[()|+*?]|\{[0-9]+(?:,[0-9]*)?\})+$")
});
static RE_SHELL_SYNTAX_ESCAPE: GoRe = GoRe::new(|| go_regex(r"\\[()|{}\[\]]"));
static RE_BRACKET: GoRe = GoRe::new(|| go_regex(r"\[[^\]]*\]"));

/// `validatingRegex`: the regular expression of a `[[ x =~ re ]]` test holds an anchored pattern that no newline
/// can match, and the character set it allows is harmless for the destination.
pub fn validating_regex(re: &str, dest: &str) -> bool {
    if !re.starts_with('^') || !re.ends_with('$') || re.ends_with(r"\$") || re.len() < 2 {
        return false;
    }
    let inner = &re[1..re.len() - 1];
    if !RE_SAFE_REGEX_ATOM.is_match(inner) {
        return false;
    }
    for br in RE_BRACKET.find_iter(inner) {
        let br = br.as_str();
        if set_has_newline(br) || !set_safe(&br[1..br.len() - 1], strict_dest(dest)) {
            return false;
        }
    }
    if strict_dest(dest) && (inner.contains(['.', '/']) || inner.contains(r"\w")) {
        return false;
    }
    if dest == DEST_SHELL && RE_SHELL_SYNTAX_ESCAPE.is_match(inner) {
        return false; // `\(`, `\|`, `\{` ... match the characters that a shell parses
    }
    !inner.contains(r"\n")
}
