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

/// `safeChar`: one character that [`charset_safe`] accepts.
pub fn safe_char(r: char, for_path: bool) -> bool {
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
            let Some(scripts) = sed_scripts(c) else { return SanitizeKind::None };
            return sed_sanitizes(&scripts, c.has_flag(&["-z", "--null-data", "--zero-terminated"]), dest);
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

/// `sedSanitizes`: judges the script of sed, all its `-e` parts in order. sed works on one line at a time, so a
/// whitelist replaces every character of a line but never its newline (unless -z puts the whole input in one line):
/// a set that holds `=` still lets a value carry a second line `NAME=value`, and for a shell, where a newline ends a
/// command, no set is enough (`ok` and `id` on two lines run `id`). See [`sed_whitelists`] for the whole script that
/// cuts a value down to a set. Unlike v2, which trusted a whitelist of lines for a shell.
///
/// A script that takes the newlines out must see them first: with -z, or after `:a;N;$!ba`, which appends every
/// line to the first. See [`sed_joins_lines`] for the rest of the script.
fn sed_sanitizes(scripts: &[String], nul_separated: bool, dest: &str) -> SanitizeKind {
    let script = scripts.join("\n");
    if (nul_separated || dest != DEST_SHELL) && sed_whitelists(&script, nul_separated, dest) {
        return SanitizeKind::Charset;
    }
    let whole = sed_slurped(&script).or(nul_separated.then_some(script.as_str()));
    if whole.is_some_and(sed_joins_lines) {
        return SanitizeKind::Newline;
    }
    SanitizeKind::None
}

static RE_SED_SLURP: GoRe =
    GoRe::new(|| go_regex(r"^\s*:([A-Za-z0-9_]+)\s*[;\n]\s*N\s*[;\n]\s*\$\s*!\s*b\s*([A-Za-z0-9_]+)\s*(?:[;\n]|$)"));

/// `sedSlurped`: the rest of a script that starts with `:a;N;$!ba`, the loop that appends every line of the input
/// to the pattern space before the rest runs once on all of it. On one line, N prints it and quits: it has no newline.
fn sed_slurped(script: &str) -> Option<&str> {
    let m = RE_SED_SLURP.captures(script)?;
    let end = m.get(0)?.end();
    (m[1] == m[2]).then(|| &script[end..])
}

/// `sedJoinsLines`: the script, run on the whole input at once, replaces every newline of it, and nothing after that
/// writes one: `s/\n/ /g`. A substitution without `g`, or one with a number, leaves the later newlines, and
/// `s/\r\n//g` leaves a newline without a return before it. Unlike v2, which trusted any script with such a
/// substitution in it (`sed -z 's/\n/ /'`).
fn sed_joins_lines(script: &str) -> bool {
    sed_cuts(script, &newline_substitution, &|t| !writes_newline(t))
}

/// `newlineSubstitution`: `s/\n/REPL/g`, or `\s` or `[[:space:]]` in place of `\n`, with `*` or `\+` after it. The
/// match is a newline, so a replacement that copies it (`&`, or `\0`, which GNU sed reads as `&`) writes it back.
fn newline_substitution(pattern: &str, repl: &str, flags: &str) -> bool {
    let atom = pattern.strip_suffix(r"\+").or_else(|| pattern.strip_suffix('*')).unwrap_or(pattern);
    matches!(atom, r"\n" | r"\s" | "[[:space:]]")
        && !writes_newline(repl)
        && !copies_match(repl)
        && flags.contains('g')
        && flags.chars().all(|f| matches!(f, 'g' | 'I' | 'i' | 'p' | 'm' | 'M'))
}

/// `copiesMatch`: a replacement of `s` writes back what the pattern matched: `&`, or a reference to a group (`\0` to
/// `\9`). `\&` is an ampersand.
fn copies_match(repl: &str) -> bool {
    let b = repl.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'&' => return true,
            b'\\' if b.get(i + 1).is_some_and(u8::is_ascii_digit) => return true,
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    false
}

/// `writesNewline`: a replacement of `s` or the second set of `y` writes a newline or a return: as itself, or as
/// `\n`, `\r`, or one by number (`\o12`, `\d10`, `\x0a`, `\cJ`).
fn writes_newline(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\n' | b'\r' => return true,
            b'\\' if matches!(b.get(i + 1), Some(b'n' | b'r' | b'o' | b'd' | b'x' | b'c' | b'\n')) => return true,
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    false
}

/// `sedScripts`: the parts of the script of sed in the order sed runs them: the values of `-e` and `--expression`,
/// or the first operand when there is none. None when a part is not static, comes from a file (`-f`), or an option
/// is not known, so the script cannot be judged. sed has no table of options with values in the analyzer, so
/// `-e SCRIPT` is read here from the words.
fn sed_scripts(c: &Command) -> Option<Vec<String>> {
    let mut scripts = Vec::new();
    let mut first_operand = None;
    let mut end_of_flags = false;
    let mut i = 0;
    while i < c.args.len() {
        let w = &c.args[i];
        let v = w.value.as_str();
        i += 1;
        if end_of_flags || !v.starts_with('-') || v == "-" || w.raw.starts_with('$') {
            if first_operand.is_none() {
                first_operand = Some(w.clone());
            }
            continue;
        }
        if v == "--" {
            end_of_flags = true;
            continue;
        }
        if !static_word(w) {
            return None;
        }
        if let Some(long) = v.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, val)) => (n, Some(val.to_string())),
                None => (long, None),
            };
            match name {
                "expression" => {
                    let value = match value {
                        Some(val) => val,
                        None => {
                            let next = c.args.get(i)?;
                            i += 1;
                            if !static_word(next) {
                                return None;
                            }
                            next.value.clone()
                        }
                    };
                    scripts.push(value);
                }
                "quiet" | "silent" | "regexp-extended" | "null-data" | "zero-terminated" | "separate"
                | "unbuffered" | "posix" | "sandbox" | "debug" | "follow-symlinks" | "in-place" | "line-length" => {}
                _ => return None,
            }
            continue;
        }
        for (j, ch) in v.char_indices().skip(1) {
            match ch {
                'n' | 'E' | 'r' | 's' | 'u' | 'z' => {}
                // -i[SUFFIX] and -l N: the rest of the word is their value
                'i' => break,
                'l' => {
                    if j + 1 == v.len() {
                        i += 1;
                    }
                    break;
                }
                'e' => {
                    let rest = &v[j + 1..];
                    if rest.is_empty() {
                        let next = c.args.get(i)?;
                        i += 1;
                        if !static_word(next) {
                            return None;
                        }
                        scripts.push(next.value.clone());
                    } else {
                        scripts.push(rest.to_string());
                    }
                    break;
                }
                _ => return None,
            }
        }
    }
    if scripts.is_empty() {
        let w = first_operand?;
        if !static_word(&w) {
            return None;
        }
        scripts.push(w.value.clone());
    }
    Some(scripts)
}

/// `sedWhitelists`: the script of sed cuts every line down to a harmless set, and nothing after that brings back a
/// character outside it (see [`sed_cuts`]): the cut is a substitution `s/[^SET]/REPL/g`, and later replacements are
/// held to the set. The replacement is held to the same set as the kept characters: `s/[^a-z]/;/g` keeps every `;`
/// of the value, and `s/[^a-z]/./g` writes dots to a path. Unlike v2, which trusted a script when any part of it was
/// a whitelist (`s/[^a-z]/-/g;s/x/;/g` turns `truexid` into `true;id`).
fn sed_whitelists(script: &str, nul_separated: bool, dest: &str) -> bool {
    let for_path = strict_dest(dest);
    let safe_text = |t: &str| charset_safe(t, for_path) && (nul_separated || !t.contains('='));
    let cuts = |pattern: &str, repl: &str, flags: &str| {
        whitelist_substitution(pattern, repl, flags, nul_separated, for_path) && safe_text(repl)
    };
    sed_cuts(script, &cuts, &safe_text)
}

/// `sedCuts`: the script of sed holds a substitution for which `cuts(pattern, replacement, flags)` holds, that
/// applies to every line (no address, not in a block), and nothing after it undoes what it did. Before it only
/// commands that change the line without printing it (`s` without the `p`, `w` or `e` flag, `y`, `d`, blocks), after
/// it only `d`, `p`, `q` and substitutions or `y` whose replacement `keeps` accepts. Anything else, such as `n` or
/// `N` (which read a line that was not cut down), the hold space, branches or `a`, makes the script unsafe.
fn sed_cuts(script: &str, cuts: &dyn Fn(&str, &str, &str) -> bool, keeps: &dyn Fn(&str) -> bool) -> bool {
    let b = script.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut cut = false;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b';') {
            i += 1;
        }
        if i == b.len() {
            break;
        }
        if b[i] == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let Some(addressed) = sed_address(b, &mut i) else { return false };
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        let Some(&cmd) = b.get(i) else { return false };
        i += 1;
        match cmd {
            b'{' => {
                depth += 1;
                continue;
            }
            b'}' => {
                if addressed || depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            b'd' | b'D' => {}
            // q prints the line before it quits
            b'p' | b'P' | b'q' if !cut => return false,
            b'p' | b'P' | b'q' | b'Q' => {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            b's' | b'y' => {
                let Some(d) = b.get(i).copied().filter(|&d| d.is_ascii() && d != b'\\' && d != b'\n') else {
                    return false;
                };
                i += 1;
                let Some(pattern) = sed_part(script, &mut i, d, cmd == b's') else { return false };
                let Some(repl) = sed_part(script, &mut i, d, false) else { return false };
                let flags_from = i;
                while i < b.len() && b[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                let flags = &script[flags_from..i];
                if cmd == b'y' {
                    if !flags.is_empty() || cut && !keeps(repl) {
                        return false;
                    }
                } else if !cut && !addressed && depth == 0 && cuts(pattern, repl, flags) {
                    cut = true;
                } else if flags.contains(['w', 'W', 'e']) || !cut && flags.contains('p') || cut && !keeps(repl) {
                    return false;
                }
                if !flags.chars().all(|f| "gIipmM0123456789".contains(f)) {
                    return false;
                }
            }
            _ => return false,
        }
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        if i < b.len() && !matches!(b[i], b';' | b'\n' | b'}' | b'#') {
            return false;
        }
    }
    cut && depth == 0
}

/// `whitelistSubstitution`: `s/[^SET]/REPL/g` replaces every character outside a harmless set that holds no newline.
/// A number before `g` (`2g`) leaves the first matches in place.
fn whitelist_substitution(pattern: &str, repl: &str, flags: &str, nul_separated: bool, for_path: bool) -> bool {
    let Some(set) = pattern.strip_prefix("[^").and_then(|p| p.strip_suffix(']')) else { return false };
    !set.is_empty()
        && !set.contains(']')
        && set_safe(set, for_path)
        && (nul_separated || !set.contains('='))
        && !set_has_newline(repl)
        && flags.contains('g')
        && flags.chars().all(|f| matches!(f, 'g' | 'I' | 'i' | 'p'))
}

/// `sedAddress`: skips the address of a sed command (`3`, `$`, `/re/I`, `\%re%`, `first~step`, a range with `,` and
/// `!`), reporting whether there was one. None when it cannot be read.
fn sed_address(b: &[u8], i: &mut usize) -> Option<bool> {
    let mut addressed = false;
    for n in 0..2 {
        if n == 1 {
            if b.get(*i) != Some(&b',') {
                break;
            }
            *i += 1;
            if matches!(b.get(*i), Some(b'+' | b'~')) {
                *i += 1;
            }
        }
        match b.get(*i) {
            Some(c) if c.is_ascii_digit() => {
                while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'~') {
                    *i += 1;
                }
            }
            Some(b'$') => *i += 1,
            Some(&d @ (b'/' | b'\\')) => {
                let d = if d == b'\\' {
                    *i += 1;
                    b.get(*i).copied().filter(|&d| d.is_ascii() && d != b'\\' && d != b'\n')?
                } else {
                    d
                };
                *i += 1;
                let s = std::str::from_utf8(b).ok()?;
                sed_part(s, i, d, true)?;
                while *i < b.len() && matches!(b[*i], b'I' | b'M') {
                    *i += 1;
                }
            }
            _ if n == 1 => return None,
            _ => break,
        }
        addressed = true;
    }
    while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t') {
        *i += 1;
    }
    if b.get(*i) == Some(&b'!') {
        *i += 1;
        addressed = true;
    }
    Some(addressed)
}

/// `sedPart`: the text up to the next unescaped delimiter (a regular expression or a replacement of `s`), and moves
/// past the delimiter. In a regular expression, as GNU sed reads it, the delimiter does not end a bracket expression
/// (`s/[^a-z./]//g`), and a backslash in one is itself (`[\]`). None when the part is not closed on its line.
fn sed_part<'a>(script: &'a str, i: &mut usize, d: u8, regex: bool) -> Option<&'a str> {
    let b = script.as_bytes();
    let from = *i;
    while *i < b.len() {
        match b[*i] {
            b'\\' => *i += 2,
            b'\n' => return None,
            b'[' if regex => {
                *i += 1;
                if b.get(*i) == Some(&b'^') {
                    *i += 1;
                }
                if b.get(*i) == Some(&b']') {
                    *i += 1;
                }
                loop {
                    match b.get(*i)? {
                        b']' => break,
                        b'\n' => return None,
                        b'[' if matches!(b.get(*i + 1), Some(b':' | b'=' | b'.')) => {
                            let close = [b[*i + 1], b']'];
                            *i += 2;
                            while b.get(*i..*i + 2)? != close {
                                *i += 1;
                            }
                            *i += 2;
                        }
                        _ => *i += 1,
                    }
                }
                *i += 1;
            }
            c if c == d => {
                *i += 1;
                return Some(&script[from..*i - 1]);
            }
            _ => *i += 1,
        }
    }
    None
}

/// `keepsSanitized`: the stage of a pipeline, which comes after the sanitizing one, cannot bring back what the
/// sanitizer took out. Only stages that select, cut or reorder the lines they get qualify, and the translations that
/// are proven not to write a newline (or, for a path, anything but a deletion; for the shell, anything outside the
/// harmless set). sed, tr, awk, printf, xargs and the like can write a newline or a dot whatever they read, so
/// unless one of them is proven harmless below the pipeline is not trusted. Unlike v2, which let a later sed or tr
/// write any character but a newline into the code of a shell (`tr -cd a-z | sed 's/x/;/g'`).
pub fn keeps_sanitized(c: &Command, dest: &str) -> bool {
    match c.name.as_str() {
        "head" | "tail" | "sort" | "uniq" | "wc" | "rev" | "tee" => true,
        "cut" => !c.has_flag(&["--output-delimiter"]),
        "tr" => tr_keeps(c, dest),
        "sed" => !strict_dest(dest) && sed_keeps(c, dest),
        _ => false,
    }
}

static RE_TR_PLAIN: GoRe = GoRe::new(|| go_regex(r"^[A-Za-z0-9 _.,:;@/+=-]*$"));

/// `trKeeps`: `tr -d SET`, `tr -s SET` and, for the environment, `tr SET1 SET2` with plain sets: none of them can
/// write a newline that was not in the input. For the shell SET2 must also be harmless: `tr x ';'` writes a `;`.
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
    if c.positional.len() == 2 && dest == DEST_SHELL {
        return set_safe(&c.positional[1].value, false);
    }
    true
}

static RE_SED_FLAGS: GoRe = GoRe::new(|| go_regex(r"^[gIi0-9]*$"));

/// `reSedEscape`: the escapes of sed that stand for a control character or a character by number: a newline (or a
/// tab, a return) in the replacement, or one `\x0a` away.
static RE_SED_ESCAPE: GoRe = GoRe::new(|| go_regex(r"\\[nrtfvaxocd0-9]"));

/// `sedPlainSubstitution`: the script is one `s/old/new/flags` (any of / | # , as the delimiter) whose parts write
/// no newline: no `\n`, `\r`, `\t` or numbered escape, and no newline. For the shell the replacement writes only
/// harmless characters and `&`, the match, which holds what the sanitizer kept.
fn sed_plain_substitution(script: &str, dest: &str) -> bool {
    let b = script.as_bytes();
    if b.len() < 4 || b[0] != b's' || !b"/|#,".contains(&b[1]) {
        return false;
    }
    let parts: Vec<&str> = script[2..].split(&script[1..2]).collect();
    if parts.len() != 3 || !RE_SED_FLAGS.is_match(parts[2]) {
        return false;
    }
    if dest == DEST_SHELL && !charset_safe(&parts[1].replace('&', ""), false) {
        return false;
    }
    !script.contains('\n') && !RE_SED_ESCAPE.is_match(script)
}

/// `sedKeeps`: only `s/old/new/flags` scripts whose parts hold no backslash and no newline; a newline in the input
/// is not possible (it was removed), so & cannot bring one either.
fn sed_keeps(c: &Command, dest: &str) -> bool {
    if c.has_flag(&["-z", "-s", "-i", "-n", "--null-data", "--in-place"]) {
        return false;
    }
    sed_scripts(c).is_some_and(|scripts| scripts.iter().all(|s| sed_plain_substitution(s, dest)))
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
        } else if matches_every_newline(pat) {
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

static RE_BRACKET_ITEM: GoRe = GoRe::new(|| go_regex(r"\[:[a-z]+:\]|\$'(?:[^'\\]|\\.)*'"));

/// `matchesEveryNewline`: the pattern of `${v//PATTERN/}` matches each newline on its own, so every one is replaced:
/// `$'\n'`, or a bracket expression that holds it (`[$'\n\r']`, `[[:space:]]`). `$'\r'` leaves the newlines, and
/// `$'\r\n'` or `x$'\n'` leave a newline that has nothing else before it. Unlike v2, which trusted any pattern that
/// held one of these.
fn matches_every_newline(pat: &str) -> bool {
    if pat == r"$'\n'" {
        return true;
    }
    let Some(inner) = pat.strip_prefix('[').and_then(|p| p.strip_suffix(']')) else { return false };
    if inner.starts_with(['^', '!']) || RE_BRACKET_ITEM.replace_all(inner, "").contains(['[', ']']) {
        return false;
    }
    RE_BRACKET_ITEM.find_iter(inner).any(|m| match m.as_str() {
        "[:space:]" | "[:cntrl:]" => true,
        item => item.starts_with("$'") && ansi_c_has_newline(&item[2..item.len() - 1]),
    })
}

/// `ansiCHasNewline`: the text of a `$'...'` string holds a newline: `\n` or `\012`.
fn ansi_c_has_newline(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if b.get(i + 1) == Some(&b'n') || b[i + 1..].starts_with(b"012") {
                return true;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    false
}

/// `subtractOnce`: removes one occurrence of each of the items from the list.
pub fn subtract_once<S: AsRef<str>>(list: Vec<String>, items: &[S]) -> Vec<String> {
    if items.is_empty() || list.is_empty() {
        return list;
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for it in items {
        *counts.entry(it.as_ref()).or_default() += 1;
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
/// can match, and the character set it allows is harmless for the destination. The anchors bind to the alternatives
/// at the top of the pattern, not to the whole of it, so each of them must be anchored at both ends (`^a$|^b$`, or
/// one group `^(a|b)$`): `^a|b$` lets `a;id` through. Unlike v2, which took the first `^` and the last `$` for the
/// anchors of the whole pattern.
pub fn validating_regex(re: &str, dest: &str) -> bool {
    let Some(alternatives) = top_level_alternatives(re) else { return false };
    alternatives.iter().all(|alt| validating_alternative(alt, dest))
}

/// `topLevelAlternatives`: the pattern split at each `|` that is outside a group and a bracket expression. None when
/// its parentheses do not match.
fn top_level_alternatives(re: &str) -> Option<Vec<&str>> {
    let b = re.as_bytes();
    let (mut out, mut from, mut depth, mut i) = (Vec::new(), 0, 0usize, 0);
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => {
                i += 1;
                if b.get(i) == Some(&b'^') {
                    i += 1;
                }
                if b.get(i) == Some(&b']') {
                    i += 1;
                }
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.checked_sub(1)?,
            b'|' if depth == 0 => {
                out.push(&re[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    out.push(&re[from..]);
    Some(out)
}

/// `validatingAlternative`: one alternative of [`validating_regex`], anchored at both ends.
fn validating_alternative(re: &str, dest: &str) -> bool {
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
